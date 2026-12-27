//! The mouse in the TUI: the key that switches mouse reporting, and how a
//! wheel notch or a click reaches the panel under the pointer.
//!
//! A frame is drawn on a `TestBackend` with `layout::render`, then mouse
//! events go to `TaskApp::on_mouse` at cells of that frame, as the terminal
//! would send them. What is asserted is the state the event left: the
//! selection, the focus, the scroll positions.

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::Terminal;

use narsor::api::ApiClient;
use narsor::tui::style::Styles;
use narsor::tui::task_app::{layout, Focus, Request, TaskApp};

use narsor_engine::domain::ExecutionStatus;

use crate::task_app_support::{
    archived, archived_step, archived_timeline, listing, queued, task, titled, with_controller,
    with_panel, with_pending, with_runner,
};

fn app() -> TaskApp {
    TaskApp::new(
        ApiClient::new("127.0.0.1:9".parse().unwrap(), "token"),
        "local",
        None,
    )
}

fn key(app: &mut TaskApp, code: KeyCode) {
    app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
}

/// Draws one frame of `app` on a `width` × `height` terminal.
fn draw(app: &mut TaskApp, width: u16, height: u16) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| layout::render(frame, app, &Styles::new(false), Instant::now()))
        .unwrap();
    terminal.backend().buffer().clone()
}

/// Row `y` of the screen, as text.
fn row(buffer: &Buffer, y: u16) -> String {
    (0..buffer.area.width)
        .map(|x| buffer[(x, y)].symbol())
        .collect()
}

/// The whole screen, as text.
fn screen(buffer: &Buffer) -> String {
    (0..buffer.area.height)
        .map(|y| row(buffer, y))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The last row of the screen: the shortcut bar.
fn bar(buffer: &Buffer) -> String {
    row(buffer, buffer.area.height - 1)
}

fn listed(count: usize) -> TaskApp {
    let mut app = app();
    let tasks = (1..=count)
        .map(|n| {
            titled(
                task(&format!("t{n}"), "queued", n as u32),
                &format!("NAR-{n}"),
            )
        })
        .collect();
    app.load(listing(tasks, "c"));
    app
}

/// Task `a` waits on an agent's question, its details are open and the keys
/// are in the answer panel's text field.
fn asking_app() -> TaskApp {
    let form = serde_json::json!({
        "execution_id": "exec-1",
        "state_id": "review_scope",
        "action_execution_id": "act-7",
        "instruction": "Która wersja API?",
        "fields": [{ "name": "answer", "type": "text", "required": true }],
        "continuation": "resume_agent",
        "episode": "ep-q",
        "requested_at": "2026-10-09T11:54:00Z"
    });
    let running = with_runner(
        with_controller(task("a", "running", 1)),
        ExecutionStatus::InputNeeded,
        "review_scope",
    );
    let mut app = app();
    app.load(listing(
        vec![titled(with_panel(with_pending(running, form)), "NAR-12")],
        "c",
    ));
    key(&mut app, KeyCode::Char(' '));
    key(&mut app, KeyCode::Enter);
    assert!(app.panel_focused());
    app
}

mod toggle {
    use super::*;

    #[test]
    fn f5_switches_mouse_reporting_off_and_on_and_the_bar_says_when_it_is_off() {
        let mut app = listed(2);
        assert!(app.mouse_captured(), "the mouse is on at start");
        assert!(!bar(&draw(&mut app, 120, 30)).contains("mouse off"));

        key(&mut app, KeyCode::Char('M'));
        assert!(app.mouse_captured(), "M is no longer the mouse key");
        key(&mut app, KeyCode::F(5));
        assert!(!app.mouse_captured());
        assert!(bar(&draw(&mut app, 120, 30)).contains("mouse off [F5]"));
        key(&mut app, KeyCode::Char('?'));
        assert!(screen(&draw(&mut app, 120, 30)).contains("mouse off:"));
        key(&mut app, KeyCode::Esc);

        key(&mut app, KeyCode::F(5));
        assert!(app.mouse_captured());
        let shown = bar(&draw(&mut app, 120, 30));
        assert!(!shown.contains("mouse off"), "{shown}");
    }

    #[test]
    fn f5_in_a_field_leaves_the_mouse_as_it_was() {
        let mut app = asking_app();
        key(&mut app, KeyCode::Enter);
        key(&mut app, KeyCode::F(5));
        key(&mut app, KeyCode::Char('M'));
        assert!(app.mouse_captured());
        let draft = app.detail().view("a").unwrap().draft_text();
        assert!(draft.contains('M'), "{draft:?}");

        let mut app = listed(1);
        key(&mut app, KeyCode::Char('/'));
        key(&mut app, KeyCode::F(5));
        key(&mut app, KeyCode::Char('M'));
        assert!(app.mouse_captured());
        assert_eq!(app.list().filter(), "M");
    }
}

/// A mouse event of `kind` at `column`, `row`.
fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
    MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

fn click(app: &mut TaskApp, column: u16, row: u16) -> Request {
    app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), column, row))
}

fn wheel_down(app: &mut TaskApp, column: u16, row: u16) {
    app.on_mouse(mouse(MouseEventKind::ScrollDown, column, row));
}

fn wheel_up(app: &mut TaskApp, column: u16, row: u16) {
    app.on_mouse(mouse(MouseEventKind::ScrollUp, column, row));
}

/// Where `text` is on the screen: its first cell.
fn find(buffer: &Buffer, text: &str) -> (u16, u16) {
    for y in 0..buffer.area.height {
        let line = row(buffer, y);
        if let Some(at) = line.find(text) {
            let column = line[..at].chars().count();
            return (u16::try_from(column).unwrap(), y);
        }
    }
    panic!("{text:?} is not on the screen:\n{}", screen(buffer));
}

/// What a stray event must not change: the selected task, the focus, the
/// filter and the order of the list.
fn what_the_operator_sees(app: &TaskApp) -> (Option<String>, Focus, String, Vec<String>) {
    (
        app.list().selected_id().map(str::to_string),
        app.focus(),
        app.list().filter().to_string(),
        app.list().rows().into_iter().map(|row| row.title).collect(),
    )
}

/// Three queued tasks, `NAR-1` to `NAR-3`.
fn queue() -> TaskApp {
    let mut app = app();
    app.load(listing(
        (1..=3)
            .map(|n| titled(queued(&format!("t{n}"), n), &format!("NAR-{n}")))
            .collect(),
        "c",
    ));
    app
}

mod routing {
    use super::*;

    #[test]
    fn a_click_on_a_task_behind_the_action_menu_changes_nothing_behind_it() {
        let mut app = queue();
        key(&mut app, KeyCode::Char('.'));
        assert!(app.overlay().is_some());
        let buffer = draw(&mut app, 120, 30);
        let (column, y) = find(&buffer, "NAR-3");
        let before = what_the_operator_sees(&app);

        assert_eq!(click(&mut app, column, y), Request::None);
        wheel_down(&mut app, column, y);

        assert_eq!(what_the_operator_sees(&app), before);
        assert!(app.overlay().is_some(), "the menu stays open");
    }

    #[test]
    fn the_header_the_bar_and_a_too_small_screen_take_no_clicks() {
        let mut app = queue();
        key(&mut app, KeyCode::Enter);
        let before = what_the_operator_sees(&app);
        draw(&mut app, 120, 30);
        for (column, y) in [(5, 0), (5, 29), (60, 0), (60, 29)] {
            click(&mut app, column, y);
            wheel_down(&mut app, column, y);
        }
        assert_eq!(what_the_operator_sees(&app), before);

        draw(&mut app, 50, 10);
        for (column, y) in [(2, 3), (40, 5)] {
            click(&mut app, column, y);
            wheel_down(&mut app, column, y);
        }
        assert_eq!(what_the_operator_sees(&app), before);
    }

    #[test]
    fn in_the_narrow_layout_the_mouse_reaches_only_the_panel_on_screen() {
        let mut app = queue();
        draw(&mut app, 90, 30);
        click(&mut app, 60, 10);
        assert_eq!(app.focus(), Focus::List);
    }

    #[test]
    fn moves_drags_releases_and_other_buttons_change_nothing() {
        let mut app = queue();
        let buffer = draw(&mut app, 120, 30);
        let (column, y) = find(&buffer, "NAR-3");
        let before = what_the_operator_sees(&app);
        for kind in [
            MouseEventKind::Moved,
            MouseEventKind::Drag(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
            MouseEventKind::Down(MouseButton::Right),
            MouseEventKind::Down(MouseButton::Middle),
            MouseEventKind::ScrollLeft,
            MouseEventKind::ScrollRight,
        ] {
            for (x, y) in [(column, y), (60, 10)] {
                assert_eq!(app.on_mouse(mouse(kind, x, y)), Request::None);
            }
        }
        assert_eq!(what_the_operator_sees(&app), before);
    }

    #[test]
    fn while_a_dialog_or_a_filter_is_open_the_mouse_does_nothing() {
        let mut filtering = queue();
        key(&mut filtering, KeyCode::Char('/'));
        key(&mut filtering, KeyCode::Char('N'));
        let mut help = queue();
        key(&mut help, KeyCode::Char('?'));
        assert!(help.is_help_open());
        let mut confirming = asking_app();
        key(&mut confirming, KeyCode::PageDown);
        for character in "ok".chars() {
            key(&mut confirming, KeyCode::Char(character));
        }
        key(&mut confirming, KeyCode::Enter);
        assert!(confirming.form_confirming());

        let task_cell = find(&draw(&mut queue(), 120, 30), "NAR-3");
        let answer_cell = find(&draw(&mut asking_app(), 120, 30), "NAR-12");
        let cases = [
            (filtering, task_cell),
            (help, task_cell),
            (confirming, answer_cell),
        ];
        for (mut app, (column, y)) in cases {
            draw(&mut app, 120, 30);
            let before = (what_the_operator_sees(&app), app.form_confirming());
            for (x, y) in [(column, y), (60, 10), (100, 25)] {
                wheel_down(&mut app, x, y);
                wheel_up(&mut app, x, y);
                click(&mut app, x, y);
            }
            assert_eq!(
                (what_the_operator_sees(&app), app.form_confirming()),
                before
            );
        }
    }

    #[test]
    fn a_click_on_empty_space_in_the_details_gives_them_the_focus_and_keeps_the_task() {
        let mut app = queue();
        draw(&mut app, 120, 30);
        let selected = app.list().selected_id().map(str::to_string);
        click(&mut app, 100, 25);
        assert_eq!(app.focus(), Focus::Details);
        assert_eq!(app.list().selected_id().map(str::to_string), selected);
    }
}

mod list {
    use super::*;

    /// The right part of the screen, from `column` on: the details.
    fn right_of(buffer: &Buffer, column: u16) -> String {
        (0..buffer.area.height)
            .map(|y| {
                row(buffer, y)
                    .chars()
                    .skip(usize::from(column))
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn the_wheel_over_the_list_moves_the_selection_and_leaves_the_focus_in_the_details() {
        let mut app = queue();
        key(&mut app, KeyCode::Enter);
        assert_eq!(app.focus(), Focus::Details);
        let buffer = draw(&mut app, 120, 30);
        let (column, y) = find(&buffer, "NAR-2");

        wheel_down(&mut app, column, y);
        wheel_down(&mut app, column, y);

        assert_eq!(app.list().selected_id(), Some("t3"));
        assert_eq!(app.focus(), Focus::Details);
        let buffer = draw(&mut app, 120, 30);
        let details = right_of(&buffer, find(&buffer, "╮╭").0 + 1);
        assert!(details.contains("NAR-3"), "{details}");
    }

    #[test]
    fn the_wheel_stops_at_the_first_and_the_last_task() {
        let mut app = queue();
        let buffer = draw(&mut app, 120, 30);
        let (column, y) = find(&buffer, "NAR-2");
        assert_eq!(app.list().selected_id(), Some("t1"));

        wheel_up(&mut app, column, y);
        assert_eq!(app.list().selected_id(), Some("t1"));

        for _ in 0..4 {
            wheel_down(&mut app, column, y);
        }
        assert_eq!(app.list().selected_id(), Some("t3"));
    }

    #[test]
    fn a_click_on_any_row_of_a_task_selects_it_and_keeps_the_focus_on_the_list() {
        let mut app = queue();
        let buffer = draw(&mut app, 120, 30);
        let (column, y) = find(&buffer, "NAR-3");
        assert_eq!(find(&buffer, "t3").1 + 1, y, "the title is the second row");

        assert_eq!(click(&mut app, column, y), Request::None);

        assert_eq!(app.list().selected_id(), Some("t3"));
        assert_eq!(app.focus(), Focus::List);
    }

    #[test]
    fn a_click_on_a_task_from_the_details_selects_it_and_moves_the_focus_to_the_list() {
        let mut app = queue();
        key(&mut app, KeyCode::Enter);
        let buffer = draw(&mut app, 120, 30);
        let (column, y) = find(&buffer, "NAR-2");

        click(&mut app, column, y);

        assert_eq!(app.list().selected_id(), Some("t2"));
        assert_eq!(app.focus(), Focus::List);
    }

    #[test]
    fn a_click_on_an_archived_task_selects_it_and_its_kept_run_follows() {
        let mut app = queue();
        app.on_key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::ALT));
        app.open_history(listing(
            vec![archived("old", "NAR-9", 5), archived("older", "NAR-8", 1)],
            "c",
        ));
        for (id, state) in [("old", "planning"), ("older", "reviewing")] {
            app.on_history_timeline(
                id,
                Ok(archived_timeline(
                    id,
                    vec![archived_step(state, "claude", "opus", 0.4)],
                )),
            );
        }
        let buffer = draw(&mut app, 120, 30);
        assert!(screen(&buffer).contains("planning"), "{}", screen(&buffer));
        let (column, y) = find(&buffer, "NAR-8");

        click(&mut app, column, y);

        assert_eq!(app.history().unwrap().selected(), 1);
        let shown = screen(&draw(&mut app, 120, 30));
        assert!(shown.contains("reviewing"), "{shown}");
        assert!(!shown.contains("planning"), "{shown}");
    }

    fn selected_step(app: &TaskApp) -> String {
        let history = app.history().unwrap();
        let detail = history.selected_detail().unwrap();
        detail.progress().selected_label().unwrap().to_string()
    }

    #[test]
    fn a_click_on_an_archived_step_selects_it_and_beside_the_list_does_nothing() {
        let mut app = queue();
        app.on_key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::ALT));
        app.open_history(listing(vec![archived("old", "NAR-9", 5)], "c"));
        app.on_history_timeline(
            "old",
            Ok(archived_timeline(
                "old",
                vec![
                    archived_step("plan", "claude", "opus", 0.4),
                    archived_step("review", "claude", "opus", 0.2),
                ],
            )),
        );
        app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let buffer = draw(&mut app, 160, 30);
        let (column, review_row) = find(&buffer, "review #1");
        let (_, plan_row) = find(&buffer, "plan #1");

        click(&mut app, column, review_row);
        assert_eq!(selected_step(&app), "review #1");

        click(&mut app, 159, plan_row);
        wheel_up(&mut app, 159, plan_row);
        assert_eq!(selected_step(&app), "review #1");
    }
}

mod details {
    use super::*;

    use narsor::tui::task_app::detail::DetailRead;
    use narsor::tui::task_app::tabs::conversation::{AttemptRead, Conversation};
    use narsor::tui::task_app::DetailTab;
    use narsor::tui::transcript::{TranscriptEntry, TranscriptEntryId};
    use narsor_engine::controller_protocol::{ExecutionEventsResponse, ExecutionEventsSource};
    use narsor_engine::engine::{ConversationState, PositionStatus};

    use crate::task_app_support::{execution_events, position, timeline};

    /// Running task `a`, selected, with the keys on the list and its details
    /// on *Conversation*.
    fn running_app() -> TaskApp {
        let running = with_runner(
            with_controller(task("a", "running", 1)),
            ExecutionStatus::Running,
            "edit",
        );
        let mut app = app();
        app.load(listing(vec![titled(running, "NAR-1")], "c"));
        assert_eq!(app.detail().tab(), DetailTab::Conversation);
        app
    }

    /// Puts the keys in the details and opens `tab` there.
    fn open_tab(app: &mut TaskApp, tab: DetailTab) {
        key(app, KeyCode::Enter);
        assert_eq!(app.focus(), Focus::Details);
        while app.detail().tab() != tab {
            key(app, KeyCode::Char(']'));
        }
    }

    /// Entries `from..=to` of the step `edit`: a header `AGENT · nn` and two
    /// lines, `line nn` and `more nn`, `nn` two digits.
    fn entries(from: u64, to: u64) -> AttemptRead {
        AttemptRead {
            entries: (from..=to)
                .map(|n| {
                    TranscriptEntry::new(
                        TranscriptEntryId::from(format!("{n:02}")),
                        vec![format!("line {n:02}"), format!("more {n:02}")],
                        Vec::new(),
                    )
                    .with_header(format!("AGENT · {n:02}"))
                })
                .collect(),
            next_entry: to,
            closed: false,
            truncated_tail: false,
            complete: true,
            no_record: false,
            source: ExecutionEventsSource::Runner,
            recorded_at: None,
        }
    }

    fn read_entries(app: &mut TaskApp, from: u64, to: u64) {
        app.on_detail_reads(
            "a",
            1,
            vec![DetailRead::Attempt {
                attempt_id: "act-edit".into(),
                from: from - 1,
                result: Ok(entries(from, to)),
            }],
        );
    }

    /// [`running_app`] whose step `edit` said 30 entries, more than its
    /// window shows; *Conversation* follows the newest one.
    fn talking_app() -> TaskApp {
        let mut app = running_app();
        let mut edit = position("edit", PositionStatus::InProgress);
        edit.conversation = ConversationState::Recorded;
        app.on_detail_reads(
            "a",
            1,
            vec![DetailRead::Timeline(Ok(timeline(
                "a",
                vec![edit],
                Some("edit #1"),
            )))],
        );
        read_entries(&mut app, 1, 30);
        app
    }

    fn conversation(app: &TaskApp) -> &Conversation {
        app.detail().view("a").unwrap().conversation()
    }

    #[test]
    fn a_notch_up_over_a_followed_conversation_scrolls_three_lines_and_stops_the_follow() {
        // 31 rows: the activity row and the blank row above it take two rows
        // of the window, so the window is as high as it was at 30 rows.
        let mut app = talking_app();
        let buffer = draw(&mut app, 120, 31);
        let bottom = conversation(&app).transcript().scroll_offset();
        assert!(conversation(&app).follows());
        let (column, y) = find(&buffer, "line 29");

        wheel_up(&mut app, column, y);

        let transcript = conversation(&app).transcript();
        assert_eq!(transcript.scroll_offset(), bottom - 3);
        assert!(!transcript.is_following_end());
        assert!(!conversation(&app).follows());
        assert_eq!(app.focus(), Focus::List, "the wheel leaves the focus");

        read_entries(&mut app, 31, 32);
        draw(&mut app, 120, 31);
        assert_eq!(
            conversation(&app).transcript().scroll_offset(),
            bottom - 3,
            "new entries do not move the view"
        );
    }

    #[test]
    fn a_notch_down_at_the_bottom_of_a_conversation_stays_where_page_down_stays() {
        let mut app = talking_app();
        let buffer = draw(&mut app, 120, 30);
        let bottom = conversation(&app).transcript().scroll_offset();
        let (column, y) = find(&buffer, "line 29");

        wheel_down(&mut app, column, y);
        assert_eq!(conversation(&app).transcript().scroll_offset(), bottom);

        key(&mut app, KeyCode::Enter);
        key(&mut app, KeyCode::PageDown);
        assert_eq!(conversation(&app).transcript().scroll_offset(), bottom);
    }

    #[test]
    fn a_click_on_an_entry_of_the_conversation_selects_it_and_focuses_the_details() {
        let mut app = talking_app();
        let buffer = draw(&mut app, 120, 30);
        let (column, y) = find(&buffer, "line 28");

        click(&mut app, column, y);

        let transcript = conversation(&app).transcript();
        assert_eq!(
            transcript.selected_entry(),
            Some(&TranscriptEntryId::from("act-edit/28"))
        );
        assert!(!conversation(&app).follows());
        assert_eq!(app.focus(), Focus::Details);
    }

    #[test]
    fn a_notch_over_info_scrolls_it_and_leaves_the_focus_on_the_list() {
        let mut app = running_app();
        open_tab(&mut app, DetailTab::Info);
        key(&mut app, KeyCode::Esc);
        assert_eq!(app.focus(), Focus::List);
        let buffer = draw(&mut app, 120, 20);
        let (column, y) = find(&buffer, "Info");

        wheel_down(&mut app, column, y + 3);

        assert_eq!(app.detail().view("a").unwrap().info().top(), 3);
        assert_eq!(app.focus(), Focus::List);
    }

    #[test]
    fn a_notch_over_the_events_moves_the_cursor_three_events_and_stops_at_the_last() {
        let mut app = running_app();
        open_tab(&mut app, DetailTab::Events);
        app.on_detail_read(
            "a",
            1,
            DetailRead::Events {
                after: 0,
                result: Ok(ExecutionEventsResponse::Available {
                    events: execution_events(8),
                    has_more: false,
                    source: ExecutionEventsSource::Runner,
                }),
            },
        );
        key(&mut app, KeyCode::Home);
        let cursor = |app: &TaskApp| app.detail().view("a").unwrap().events().cursor();
        assert_eq!(cursor(&app), 0);
        let buffer = draw(&mut app, 120, 30);
        let (column, y) = find(&buffer, "state-2");

        wheel_down(&mut app, column, y);
        assert_eq!(cursor(&app), 3);

        for _ in 0..3 {
            draw(&mut app, 120, 30);
            wheel_down(&mut app, column, y);
        }
        assert_eq!(cursor(&app), 7);

        // Over the open detail of an event the notch scrolls the detail and
        // leaves the event selected.
        key(&mut app, KeyCode::Enter);
        assert!(app.detail().view("a").unwrap().events().is_detail_open());
        let buffer = draw(&mut app, 120, 30);
        let (column, y) = find(&buffer, "details of the event");
        wheel_up(&mut app, column, y + 1);
        assert_eq!(cursor(&app), 7);
    }
}

mod progress {
    use super::*;

    use narsor::tui::task_app::detail::DetailRead;
    use narsor::tui::task_app::tabs::conversation::AttemptRead;
    use narsor::tui::task_app::{DetailTab, StepFocus};
    use narsor::tui::transcript::{TranscriptEntry, TranscriptEntryId, TranscriptState};
    use narsor_engine::controller_protocol::ExecutionEventsSource;
    use narsor_engine::engine::{ConversationState, PositionStatus};

    use crate::task_app_support::{position, timeline};

    /// The conversation of step `state`: entries `ids`, each a header
    /// `AGENT · id` and a line `line id`.
    fn read_step(app: &mut TaskApp, state: &str, ids: &[String]) {
        let entries = ids
            .iter()
            .map(|id| {
                TranscriptEntry::new(
                    TranscriptEntryId::from(id.as_str()),
                    vec![format!("line {id}")],
                    Vec::new(),
                )
                .with_header(format!("AGENT · {id}"))
            })
            .collect();
        let read = AttemptRead {
            entries,
            next_entry: ids.len() as u64,
            closed: false,
            truncated_tail: false,
            complete: true,
            no_record: false,
            source: ExecutionEventsSource::Runner,
            recorded_at: None,
        };
        app.on_detail_read(
            "a",
            1,
            DetailRead::Attempt {
                attempt_id: format!("act-{state}"),
                from: 0,
                result: Ok(read),
            },
        );
    }

    fn ids(count: usize) -> Vec<String> {
        (1..=count).map(|n| format!("{n:02}")).collect()
    }

    /// Running task `a` on *Progress* with the keys on the list: `plan` and
    /// `review_api` done, three entries each, `implement` running and
    /// followed, its conversation not read yet.
    fn progress_app() -> TaskApp {
        let running = with_runner(
            with_controller(task("a", "running", 1)),
            ExecutionStatus::Running,
            "implement",
        );
        let mut app = app();
        app.load(listing(vec![titled(running, "NAR-1")], "c"));
        key(&mut app, KeyCode::Enter);
        for _ in 0..DetailTab::ALL.len() {
            if app.detail().tab() == DetailTab::Progress {
                break;
            }
            key(&mut app, KeyCode::Char(']'));
        }
        assert_eq!(app.detail().tab(), DetailTab::Progress);
        key(&mut app, KeyCode::Esc);
        assert_eq!(app.focus(), Focus::List);
        let positions = [
            ("plan", PositionStatus::Succeeded),
            ("review_api", PositionStatus::Succeeded),
            ("implement", PositionStatus::InProgress),
        ]
        .into_iter()
        .map(|(state, status)| {
            let mut step = position(state, status);
            step.conversation = ConversationState::Recorded;
            step
        })
        .collect();
        app.on_detail_read(
            "a",
            1,
            DetailRead::Timeline(Ok(timeline("a", positions, Some("implement #1")))),
        );
        read_step(&mut app, "plan", &ids(3));
        read_step(&mut app, "review_api", &ids(3));
        assert_eq!(selected_step(&app).as_deref(), Some("implement #1"));
        app
    }

    fn selected_step(app: &TaskApp) -> Option<String> {
        app.detail()
            .view("a")?
            .progress()
            .selected_label()
            .map(str::to_string)
    }

    fn step_transcript(app: &TaskApp) -> &TranscriptState {
        app.detail()
            .view("a")
            .unwrap()
            .step_conversation()
            .unwrap()
            .transcript()
    }

    fn selected_entry(app: &TaskApp) -> Option<String> {
        step_transcript(app)
            .selected_entry()
            .map(|id| id.as_str().rsplit('/').next().unwrap().to_string())
    }

    fn paused(app: &TaskApp) -> bool {
        app.detail().view("a").unwrap().progress().is_paused()
    }

    /// Clicks the first cell of `text` on a freshly drawn frame.
    fn click_on(app: &mut TaskApp, text: &str) {
        let (column, y) = find(&draw(app, 120, 30), text);
        click(app, column, y);
    }

    #[test]
    fn a_click_on_a_step_focuses_the_axis_and_selects_that_step() {
        let mut app = progress_app();

        click_on(&mut app, "review_api");

        assert_eq!(app.focus(), Focus::Details);
        assert_eq!(app.step_focus(), StepFocus::Axis);
        assert_eq!(selected_step(&app).as_deref(), Some("review_api #1"));

        click_on(&mut app, "line 02");
        assert_eq!(app.step_focus(), StepFocus::Conversation);
        click_on(&mut app, "plan");
        assert_eq!(app.step_focus(), StepFocus::Axis);
        assert!(!paused(&app));
        assert_eq!(selected_step(&app).as_deref(), Some("plan #1"));
    }

    #[test]
    fn a_click_in_the_steps_conversation_enters_it_and_selects_the_entry() {
        let mut app = progress_app();
        click_on(&mut app, "review_api");

        click_on(&mut app, "line 02");

        assert_eq!(app.focus(), Focus::Details);
        assert_eq!(app.step_focus(), StepFocus::Conversation);
        assert!(paused(&app), "the axis holds the step");
        assert_eq!(selected_step(&app).as_deref(), Some("review_api #1"));
        assert_eq!(selected_entry(&app).as_deref(), Some("02"));
    }

    #[test]
    fn a_click_where_the_step_has_no_conversation_yet_only_focuses_the_axis() {
        let mut app = progress_app();

        click_on(&mut app, "the step conversation");

        assert_eq!(app.focus(), Focus::Details);
        assert_eq!(app.step_focus(), StepFocus::Axis);
        assert!(!paused(&app));
        assert_eq!(selected_step(&app).as_deref(), Some("implement #1"));
    }

    #[test]
    fn the_wheel_over_the_axis_steps_it_and_leaves_the_focus_on_the_list() {
        let mut app = progress_app();
        let (column, y) = find(&draw(&mut app, 120, 30), "plan");

        wheel_down(&mut app, column, y);
        assert_eq!(
            selected_step(&app).as_deref(),
            Some("implement #1"),
            "the last step stays selected"
        );

        draw(&mut app, 120, 30);
        wheel_up(&mut app, column, y);
        assert_eq!(selected_step(&app).as_deref(), Some("review_api #1"));
        assert_eq!(app.focus(), Focus::List);
    }

    #[test]
    fn a_notch_over_the_axis_from_the_steps_conversation_goes_back_to_the_axis_and_steps() {
        let mut app = progress_app();
        click_on(&mut app, "review_api");
        click_on(&mut app, "line 02");
        assert_eq!(app.step_focus(), StepFocus::Conversation);
        let (column, y) = find(&draw(&mut app, 120, 30), "plan");

        wheel_down(&mut app, column, y);

        assert_eq!(app.step_focus(), StepFocus::Axis);
        assert!(!paused(&app));
        assert_eq!(selected_step(&app).as_deref(), Some("implement #1"));
        assert_eq!(app.focus(), Focus::Details);
    }

    #[test]
    fn a_notch_over_the_steps_conversation_scrolls_three_lines_without_entering_it() {
        let mut app = progress_app();
        read_step(&mut app, "review_api", &ids(30));
        click_on(&mut app, "review_api");
        key(&mut app, KeyCode::Esc);
        assert_eq!(app.focus(), Focus::List);
        let buffer = draw(&mut app, 120, 30);
        let bottom = step_transcript(&app).scroll_offset();
        let (column, y) = find(&buffer, "line 29");

        wheel_up(&mut app, column, y);

        assert_eq!(step_transcript(&app).scroll_offset(), bottom - 3);
        assert_eq!(app.step_focus(), StepFocus::Axis);
        assert_eq!(app.focus(), Focus::List);
    }
}

mod choosers {
    use super::*;
    use crate::task_app_support::{catalogue, catalogue_workflow, registry, with_transitions};

    /// A running task whose action menu offers `Pause`, `Stop`,
    /// `Choose exit` and `Clone`, with the menu open.
    fn menu_app() -> TaskApp {
        let running = with_transitions(
            with_controller(with_runner(
                task("a", "running", 1),
                ExecutionStatus::Running,
                "implement",
            )),
            "implement",
            &[("Do review", "review", None), ("Back", "plan", None)],
            Some(&["review", "plan"]),
        );
        let mut app = app();
        app.load(listing(vec![titled(running, "NAR-1")], "c"));
        key(&mut app, KeyCode::Char('.'));
        app
    }

    fn menu_selected(app: &TaskApp) -> usize {
        app.overlay()
            .and_then(|overlay| overlay.chooser())
            .expect("the menu is open on its choice")
            .selected()
    }

    #[test]
    fn a_click_on_the_third_action_of_the_menu_selects_it_without_running_it() {
        let mut app = menu_app();
        let buffer = draw(&mut app, 120, 30);
        let (column, y) = find(&buffer, "Choose exit");

        assert_eq!(click(&mut app, column, y), Request::None);

        // Still on the first level: the submenu behind the entry is not open.
        assert_eq!(menu_selected(&app), 2);
        let labels = app.overlay().and_then(|o| o.actions()).unwrap().labels();
        assert_eq!(labels[0], "Pause");
    }

    #[test]
    fn the_wheel_inside_the_menu_moves_its_selection_and_outside_it_does_nothing() {
        let mut app = menu_app();
        let buffer = draw(&mut app, 120, 30);
        let (column, y) = find(&buffer, "Stop");

        wheel_down(&mut app, column, y);
        assert_eq!(menu_selected(&app), 1);

        let (above, row) = find(&buffer, "no steps");
        wheel_down(&mut app, above, row);
        assert_eq!(menu_selected(&app), 1);

        draw(&mut app, 120, 30);
        for _ in 0..3 {
            wheel_down(&mut app, column, y);
        }
        assert_eq!(menu_selected(&app), 3, "the wheel stops at the last action");
    }

    #[test]
    fn a_click_on_an_option_of_the_answer_panel_focuses_it_and_selects_without_sending() {
        let mut form = serde_json::json!({
            "execution_id": "exec-1",
            "state_id": "review_scope",
            "action_execution_id": "act-7",
            "instruction": "Która wersja API?",
            "fields": [{
                "name": "entry_limit_decision",
                "type": "select",
                "options": ["continue", "reset_counter"],
                "required": false
            }],
            "continuation": "entry_limit",
            "episode": "ep-q",
            "requested_at": "2026-10-09T11:54:00Z"
        });
        form["outputs"] = serde_json::json!([{ "label": "clean" }, { "label": "findings" }]);
        form["entry_limit"] = serde_json::json!({ "entries": 5, "max_entries": 5 });
        let waiting = with_runner(
            with_controller(task("a", "running", 1)),
            ExecutionStatus::InputNeeded,
            "review_scope",
        );
        let mut app = app();
        app.load(listing(
            vec![titled(with_panel(with_pending(waiting, form)), "NAR-12")],
            "c",
        ));
        key(&mut app, KeyCode::Char(' '));
        key(&mut app, KeyCode::Enter);
        let buffer = draw(&mut app, 120, 30);
        let (column, y) = find(&buffer, "id:a");
        click(&mut app, column, y);
        assert_eq!(app.focus(), Focus::List);
        let buffer = draw(&mut app, 120, 30);
        let (column, y) = find(&buffer, "Reset counter");

        assert_eq!(click(&mut app, column, y), Request::None);

        assert!(app.panel_focused());
        let panel = app.detail().view("a").unwrap().waiting();
        assert_eq!(panel.chooser().unwrap().selected(), 1);
    }

    #[test]
    fn in_the_new_task_form_the_wheel_moves_the_workflow_and_the_list_behind_takes_no_click() {
        let mut app = queue();
        app.open_new_task(
            catalogue(vec![
                catalogue_workflow("alpha", "A", vec![]),
                catalogue_workflow("beta", "B", vec![]),
                catalogue_workflow("gamma", "C", vec![]),
            ]),
            registry(vec![]),
        );
        let buffer = draw(&mut app, 120, 30);
        let (column, y) = find(&buffer, "beta");

        wheel_down(&mut app, column, y);
        assert_eq!(app.new_task_form().unwrap().chooser().selected(), 1);

        let buffer = draw(&mut app, 120, 30);
        let (column, y) = find(&buffer, "NAR-3");
        let before = what_the_operator_sees(&app);
        click(&mut app, column, y);
        wheel_down(&mut app, column, y);
        assert_eq!(what_the_operator_sees(&app), before);
        assert_eq!(app.new_task_form().unwrap().chooser().selected(), 1);
    }
}

mod notification_bar {
    use super::*;

    use narsor::api::ClientError;

    #[test]
    fn a_notification_shows_on_the_left_where_the_question_panel_takes_the_keys() {
        let mut app = asking_app();
        app.on_stream(Some(Err(ClientError::Request {
            code: "bad".into(),
            message: "x".into(),
        })));
        let bar = bar(&draw(&mut app, 120, 30));
        assert!(bar.starts_with("✗ event stream ended"), "{bar:?}");
    }
}

mod view_menu {
    use super::*;
    use narsor::tui::task_app::view_menu::MenuItem;
    use narsor::tui::task_app::MainView;

    #[test]
    fn a_click_on_the_view_name_opens_the_menu_on_the_view_and_a_second_closes_it() {
        let mut app = queue();
        let (column, y) = find(&draw(&mut app, 120, 30), "▾ Tasks");

        assert_eq!(click(&mut app, column + 2, y), Request::None);
        assert_eq!(
            app.view_menu().selected(),
            Some(MenuItem::View(MainView::Tasks))
        );

        draw(&mut app, 120, 30);
        click(&mut app, column, y);
        assert!(!app.view_menu().is_open());
    }

    #[test]
    fn a_click_on_history_in_the_menu_asks_for_the_history_as_enter_on_it_does() {
        let mut app = queue();
        let (column, y) = find(&draw(&mut app, 120, 30), "▾ Tasks");
        click(&mut app, column, y);
        let (column, y) = find(&draw(&mut app, 120, 30), "History");

        let request = click(&mut app, column, y);

        assert_eq!(request, Request::SwitchView(MainView::History));
        assert!(!app.view_menu().is_open());
    }

    #[test]
    fn a_click_outside_the_open_menu_closes_it_and_the_body_does_not_act() {
        let mut app = queue();
        let buffer = draw(&mut app, 120, 30);
        let task_cell = find(&buffer, "NAR-3");
        let (column, y) = find(&buffer, "▾ Tasks");
        click(&mut app, column, y);
        draw(&mut app, 120, 30);
        let before = what_the_operator_sees(&app);

        wheel_down(&mut app, task_cell.0, task_cell.1);
        assert!(app.view_menu().is_open(), "the wheel leaves the menu open");
        click(&mut app, task_cell.0, task_cell.1);

        assert!(!app.view_menu().is_open());
        assert_eq!(what_the_operator_sees(&app), before);
    }

    #[test]
    fn on_the_too_small_screen_clicks_neither_open_nor_choose_nor_close() {
        let mut app = queue();
        draw(&mut app, 50, 10);
        for (column, y) in [(0, 0), (10, 0), (2, 3)] {
            click(&mut app, column, y);
        }
        assert!(!app.view_menu().is_open());

        app.open_view_menu(MenuItem::View(MainView::Tasks));
        let buffer = draw(&mut app, 50, 10);
        let (column, y) = find(&buffer, "History");
        for (column, y) in [(column, y), (45, 8)] {
            assert_eq!(click(&mut app, column, y), Request::None);
        }
        assert_eq!(
            app.view_menu().selected(),
            Some(MenuItem::View(MainView::Tasks))
        );
    }
}
