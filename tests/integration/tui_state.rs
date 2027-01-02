//! Tests for the TUI's state layer.
//!
//! Test the state, not the rendering: what is asserted here is what the
//! interface *decides* — which tasks it lists and in what order, what a key
//! press does to it, what it refuses to send, which request it makes of the
//! API. The application is [`narsor::tui::task_app::TaskApp`], driven over a
//! client that reaches nobody; no test starts an HTTP server.
//!
//! Besides the application: the key map's consistency, the colour roles, the
//! chooser and the connection state, the transcript presentation state, the
//! text of an old execution's events and the terminal restoration.
//!
//! The tests of the interface that U14 removed (the local `App` over
//! `/executions` and the separate `RemoteApp`) were either carried over to the
//! `task_app_*` modules below earlier (U8–U13) or exercise what the one
//! interface no longer does; the commit that removed them lists which.

use std::panic;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};
use serde_json::{json, Value};

use narsor::tui::event_text::{event_detail_lines, event_line};
use narsor::tui::transcript::{
    raw_display, DisplayMode, TranscriptEntry, TranscriptEntryId, TranscriptId, TranscriptState,
};
use narsor_engine::domain::{Event, EventData};
use narsor_engine::engine::actions::script::TRUNCATION_MARKER;

use crate::task_app_support;

/// A key press, as the event loop would deliver it.
fn key(code: KeyCode) -> KeyEvent {
    KeyEvent {
        code,
        modifiers: KeyModifiers::NONE,
        kind: KeyEventKind::Press,
        state: KeyEventState::NONE,
    }
}

/// The terminal is restored on the way out and from the panic hook.
///
/// Entering the alternate screen is not possible here — the test harness has no
/// tty — so what is proved is that the restore path *runs*: once when called
/// directly, and once from inside a panic with the hook installed. That the
/// escape sequences then reach a real terminal is the part only a person at one
/// can confirm.
#[test]
fn the_terminal_is_restored_on_exit_and_on_panic() {
    let before = narsor::tui::restore_count();
    narsor::tui::restore_terminal();
    assert_eq!(
        narsor::tui::restore_count(),
        before + 1,
        "the ordinary exit path restores the terminal"
    );

    narsor::tui::install_panic_hook();
    let before_panic = narsor::tui::restore_count();

    let result = panic::catch_unwind(|| panic!("a crash inside the interface"));
    assert!(result.is_err(), "the panic really happened");

    assert!(
        narsor::tui::restore_count() > before_panic,
        "the panic hook restored the terminal before unwinding"
    );
}

// U6: readable events and the event detail window
// ---------------------------------------------------------------------------

/// One instance of every [`EventData`] variant, with plausible field values.
///
/// Used to prove `event_line` has no leftover catch-all: a variant added here
/// without a matching hand-written arm would fail to compile, and this list
/// is the thing that would need updating to prove it — see
/// `event_line_has_no_debug_style_dump_for_any_variant`.
fn every_event_data_variant() -> Vec<EventData> {
    vec![
        EventData::WorkflowStarted {
            workflow_id: "wf".to_string(),
            workflow_version: 1,
            inputs: json!({"ticket": "ORC-7"}),
        },
        EventData::WorkflowPaused {
            reason: "waiting on a human".to_string(),
        },
        EventData::WorkflowResumed,
        EventData::WorkflowCompleted { result: json!({}) },
        EventData::WorkflowFailed {
            error: "boom".to_string(),
        },
        EventData::WorkflowCancelled {
            reason: "operator".to_string(),
        },
        EventData::StateEntered {
            state_id: "prepare".to_string(),
        },
        EventData::StateExited {
            state_id: "prepare".to_string(),
            output_label: "success".to_string(),
        },
        EventData::ActionStarted {
            action_execution_id: "a1".to_string(),
            state_id: "prepare".to_string(),
            action_type: "agent".to_string(),
            decision_by: None,
        },
        EventData::ActionCompleted {
            action_execution_id: "a1".to_string(),
            output_label: "success".to_string(),
            reason: None,
            additional_data: Default::default(),
            warnings: Vec::new(),
        },
        EventData::ActionFailed {
            action_execution_id: "a1".to_string(),
            error: "boom".to_string(),
            error_type: None,
        },
        EventData::ActionAttemptFailed {
            action_execution_id: "a1".to_string(),
            state_id: "prepare".to_string(),
            error: "boom".to_string(),
            retry_in_ms: 500,
        },
        EventData::ActionRetrying {
            action_execution_id: "a2".to_string(),
            retry_count: 1,
            state_id: Some("prepare".to_string()),
        },
        EventData::AgentSessionStarted {
            session_id: "sess".to_string(),
            harness: "claude_code".to_string(),
            action_execution_id: Some("a1".to_string()),
            resumed_session: None,
            model: None,
            effort: None,
        },
        EventData::AgentSessionCompleted {
            session_id: "sess".to_string(),
            action_execution_id: Some("a1".to_string()),
            harness_session_id: Some("hs1".to_string()),
        },
        EventData::AgentSessionFailed {
            session_id: "sess".to_string(),
            error: "boom".to_string(),
            action_execution_id: Some("a1".to_string()),
            harness_session_id: None,
        },
        EventData::AgentMessage {
            session_id: "sess".to_string(),
            content: "hello there".to_string(),
            role: "assistant".to_string(),
            action_execution_id: Some("a1".to_string()),
        },
        ignored_denial("Bash", "ls /root", Some("not allowed"), None),
        EventData::DecisionRequested {
            provider: "claude".to_string(),
        },
        EventData::DecisionMade {
            provider: "claude".to_string(),
            output_label: "success".to_string(),
            reasoning: None,
        },
        EventData::HumanInputRequested {
            instruction: "approve?".to_string(),
            reason: None,
            required_values: Vec::new(),
            answer_tail: None,
            episode: None,
        },
        EventData::human_input_received(json!({"approval_status": "approved"})),
        EventData::HumanTransitionSelected {
            from_state: "review".to_string(),
            to_state: "done".to_string(),
        },
        EventData::ExternalEventReceived {
            event_type: "hook".to_string(),
            source: "github".to_string(),
            payload: json!({}),
        },
        EventData::TransitionTaken {
            from_state: "review".to_string(),
            to_state: "done".to_string(),
            output_label: "success".to_string(),
        },
        EventData::ArtifactCreated {
            artifact_id: "art1".to_string(),
            artifact_type: "file".to_string(),
            location: "artifacts/art1".to_string(),
        },
        EventData::Error {
            message: "boom".to_string(),
            context: json!({}),
        },
    ]
}

/// AE1: a `workflow_started` event with a dozen-plus inputs stays a single
/// line in the stream, and each input gets its own line of indented JSON in
/// the detail window.
#[test]
fn workflow_started_line_is_single_line_and_detail_expands_every_input() {
    let mut inputs = serde_json::Map::new();
    for index in 0..14 {
        inputs.insert(format!("field_{index}"), json!(format!("value-{index}")));
    }
    let event = Event::new(
        "exec-1".to_string(),
        EventData::WorkflowStarted {
            workflow_id: "wf".to_string(),
            workflow_version: 1,
            inputs: Value::Object(inputs),
        },
        1,
    );

    let line = event_line(&event);
    assert_eq!(line.lines().count(), 1, "the stream line stays one line");

    let detail = event_detail_lines(&event);
    for index in 0..14 {
        let needle = format!("field_{index}");
        assert!(
            detail.iter().any(|line| line.contains(&needle)),
            "input {needle} is present in the detail window"
        );
    }
}

/// Edge case: `event_line` never leaks a Rust `Debug` dump, for any variant —
/// every hand-written arm in the function stays free of `{`, which a derived
/// `Debug` for a struct-like variant always contains (e.g. `AgentMessage {`).
#[test]
fn event_line_has_no_debug_style_dump_for_any_variant() {
    for (index, data) in every_event_data_variant().into_iter().enumerate() {
        let event = Event::new("exec-1".to_string(), data, index as u64);
        let line = event_line(&event);
        assert!(
            !line.contains('{'),
            "event_line leaked a Debug-style dump: {line:?}"
        );
    }
}

/// Edge case: content with ANSI escapes and control characters reaches the
/// detail window with no raw control bytes left in it.
#[test]
fn event_detail_lines_strip_ansi_and_control_characters() {
    let event = Event::new(
        "exec-1".to_string(),
        EventData::Error {
            message: "boom\u{1b}[31mRED\u{1b}[0m\u{7}".to_string(),
            context: json!({"raw": "col1\tcol2\u{7}tail"}),
        },
        1,
    );

    let detail = event_detail_lines(&event);
    for line in &detail {
        assert!(
            !line.chars().any(|c| c.is_control() && c != '\n'),
            "a raw control byte survived sanitization: {line:?}"
        );
    }
    assert!(
        detail.iter().any(|line| line.contains("RED")),
        "the visible text around the escape codes is still there"
    );
}

/// Edge case: an `AgentMessage` whose content the executor truncated is
/// flagged in the detail window.
#[test]
fn truncated_agent_message_is_flagged_in_the_detail_window() {
    let content = format!("partial output{TRUNCATION_MARKER}");
    let event = Event::new(
        "exec-1".to_string(),
        EventData::AgentMessage {
            session_id: "sess".to_string(),
            content,
            role: "assistant".to_string(),
            action_execution_id: Some("a1".to_string()),
        },
        1,
    );

    let detail = event_detail_lines(&event);
    assert!(
        detail
            .iter()
            .any(|line| line.to_lowercase().contains("truncated")),
        "the truncation is flagged: {detail:?}"
    );
    assert!(
        detail.iter().any(|line| line.contains("conversation tab")),
        "the window points at the conversation tab: {detail:?}"
    );
}

/// R22: an observer's answer names the observer, its run and the reason
/// its script gave; a person's answer reads as before.
#[test]
fn an_observers_answer_line_names_the_observer_its_run_and_reason() {
    let answer = |observer: Option<narsor_protocol::controller::TaskProvenance>| {
        Event::new(
            "exec-1".to_string(),
            EventData::HumanInputReceived {
                input: json!({}),
                answered_by: Some(if observer.is_some() {
                    narsor_protocol::event::AnsweredBy::Observer
                } else {
                    narsor_protocol::event::AnsweredBy::Operator
                }),
                close_reason: None,
                episode: Some("input-1".to_string()),
                output_label: Some("check_feedback".to_string()),
                artifacts: None,
                variables: None,
                comment: Some("label removed\nmore".to_string()),
                observer,
            },
            1,
        )
    };

    let by_observer = event_line(&answer(Some(narsor_protocol::controller::TaskProvenance {
        observer_id: "obs-1".to_string(),
        observer_name: "gitlab-mr".to_string(),
        run_id: "obs-1.3".to_string(),
    })));
    let by_person = event_line(&answer(None));

    assert!(
        by_observer.contains(
            "human_input_received  observer gitlab-mr (run obs-1.3) → check_feedback: label removed"
        ),
        "{by_observer}"
    );
    assert!(!by_observer.contains("more"), "{by_observer}");
    assert!(
        by_person.contains("human_input_received  operator → check_feedback"),
        "{by_person}"
    );
    assert!(!by_person.contains("label removed"), "{by_person}");
}

// ---------------------------------------------------------------------------
// U1: shared transcript presentation state
// ---------------------------------------------------------------------------

fn transcript_entry(id: &str, lines: &[&str]) -> TranscriptEntry {
    TranscriptEntry::new(
        TranscriptEntryId::from(id),
        lines.iter().map(|line| (*line).to_string()).collect(),
        id.as_bytes().to_vec(),
    )
}

#[test]
fn transcript_cursor_moves_between_entries_not_wrapped_lines() {
    let mut transcript = TranscriptState::new(TranscriptId::from("attempt-a"));
    transcript.load(vec![
        transcript_entry("one", &["line 0", "line 1", "line 2", "line 3"]),
        transcript_entry("two", &["next entry"]),
    ]);
    transcript.set_viewport(3);

    transcript.to_top();
    assert_eq!(
        transcript.selected_entry(),
        Some(&TranscriptEntryId::from("one"))
    );
    transcript.line_down();
    assert_eq!(
        transcript.selected_entry(),
        Some(&TranscriptEntryId::from("two"))
    );
    transcript.line_up();
    assert_eq!(
        transcript.selected_entry(),
        Some(&TranscriptEntryId::from("one"))
    );
}

#[test]
fn transcript_opens_at_end_and_preserves_an_older_anchor_on_append() {
    let mut empty = TranscriptState::new(TranscriptId::from("empty-attempt"));
    empty.load(Vec::new());
    assert!(empty.is_following_end());
    assert_eq!(empty.scroll_offset(), 0);
    empty.append(vec![transcript_entry("first", &["first line"])]);
    assert!(empty.is_following_end());

    let mut transcript = TranscriptState::new(TranscriptId::from("attempt-a"));
    transcript.set_viewport(2);
    transcript.load(vec![
        transcript_entry("one", &["one-a", "one-b"]),
        transcript_entry("two", &["two-a", "two-b"]),
    ]);
    // Each entry is a header and its lines, with a blank line between
    // entries: 3 + 1 + 3 lines, the last two in view.
    assert_eq!(transcript.scroll_offset(), 5);
    assert!(transcript.is_following_end());

    transcript.append(vec![transcript_entry("three", &["three-a"])]);
    assert_eq!(transcript.scroll_offset(), 8);
    assert!(transcript.is_following_end());

    transcript.to_top();
    let anchor = transcript.anchor().expect("anchor while reading");
    assert_eq!(anchor.entry_id, TranscriptEntryId::from("one"));
    assert_eq!(anchor.logical_line, 0);
    assert!(!transcript.is_following_end());

    transcript.append(vec![transcript_entry("four", &["four-a"])]);
    assert_eq!(transcript.anchor(), Some(anchor));
    assert_eq!(transcript.scroll_offset(), 0);
}

#[test]
fn transcript_reanchors_across_detail_mode_resize_and_missing_entry() {
    let mut transcript = TranscriptState::new(TranscriptId::from("attempt-a"));
    transcript.set_viewport(2);
    transcript.load(vec![
        transcript_entry("one", &["one-a", "one-b"]),
        transcript_entry("two", &["two-a", "two-b"])
            .with_detail_lines(vec!["detail-a".into(), "detail-b".into()]),
    ]);
    transcript.to_top();
    transcript.line_down();
    let anchor = transcript.anchor().unwrap();

    assert_eq!(anchor.entry_id, TranscriptEntryId::from("two"));

    transcript.toggle_expanded(&TranscriptEntryId::from("two"));
    assert_eq!(transcript.anchor(), Some(anchor));
    // The anchor is the top of the viewport, not the cursor. Raw mode has
    // one line per entry, so the viewport of two lines cannot start on `two`
    // and stops on the blank line after `one`; the cursor stays on `two`.
    transcript.set_mode(DisplayMode::Raw);
    assert_eq!(
        transcript.anchor().unwrap().entry_id,
        TranscriptEntryId::from("one")
    );
    assert_eq!(
        transcript.selected_entry(),
        Some(&TranscriptEntryId::from("two"))
    );
    // A height change keeps the bottom line: the view ended on `two`, so
    // the one-line view shows `two`. The cursor does not move.
    transcript.set_viewport(1);
    assert_eq!(
        transcript.anchor().unwrap().entry_id,
        TranscriptEntryId::from("two")
    );
    assert_eq!(
        transcript.selected_entry(),
        Some(&TranscriptEntryId::from("two"))
    );

    transcript.replace_entries(vec![transcript_entry("two", &["replacement"])]);
    assert_eq!(
        transcript.anchor().unwrap().entry_id,
        TranscriptEntryId::from("two")
    );
    assert_eq!(transcript.scroll_offset(), 0);
}

#[test]
fn transcript_expansion_is_scoped_to_its_conversation() {
    let entry = TranscriptEntryId::from("1");
    let mut first = TranscriptState::new(TranscriptId::from("attempt-a"));
    first.load(vec![
        transcript_entry("1", &["body"]).with_detail_lines(vec!["detail".into()])
    ]);
    first.toggle_expanded(&entry);
    assert!(first.is_expanded(&entry));

    first.set_conversation(TranscriptId::from("attempt-b"));
    assert!(!first.is_expanded(&entry));
    first.set_conversation(TranscriptId::from("attempt-a"));
    assert!(first.is_expanded(&entry));
}

#[test]
fn transcript_raw_display_is_terminal_safe_and_readable() {
    let raw = b"before\x1b[31m\0\r\tafter\xff";
    let shown = raw_display(raw);
    assert!(shown.contains("\\x1b"));
    assert!(shown.contains("\\x00"));
    assert!(shown.contains("\\r"));
    assert!(shown.contains("\\t"));
    assert!(!shown.contains('\r'));
    assert!(!shown.contains('\t'));
    assert!(shown.contains("before"));
    assert!(shown.contains("after"));
}

#[test]
fn transcript_keeps_entry_raw_separate_from_global_raw() {
    let mut transcript = TranscriptState::new(TranscriptId::from("attempt-a"));
    transcript.load(vec![transcript_entry("one", &["readable"])]);
    transcript.toggle_selected_raw();
    assert!(transcript.is_raw(&TranscriptEntryId::from("one")));
    assert_eq!(transcript.mode(), DisplayMode::Rendered);
    transcript.toggle_mode();
    assert_eq!(transcript.mode(), DisplayMode::Raw);
    transcript.toggle_selected_raw();
    assert!(
        transcript.is_raw(&TranscriptEntryId::from("one")),
        "global raw must not mutate hidden entry state"
    );
}

#[test]
fn transcript_cycles_agent_views_without_losing_the_selected_source() {
    let mut transcript = TranscriptState::new(TranscriptId::from("attempt-a"));
    transcript.load(vec![
        transcript_entry("one", &["first"]),
        transcript_entry("two", &["second"]),
    ]);
    transcript.to_top();
    transcript.next_conversation_view();
    assert_eq!(transcript.mode(), DisplayMode::Chronology);
    assert_eq!(
        transcript.selected_entry(),
        Some(&TranscriptEntryId::from("one"))
    );
    transcript.next_conversation_view();
    assert_eq!(transcript.mode(), DisplayMode::Raw);
    transcript.next_conversation_view();
    assert_eq!(transcript.mode(), DisplayMode::Rendered);
    assert_eq!(
        transcript.selected_entry(),
        Some(&TranscriptEntryId::from("one"))
    );
}

#[test]
fn transcript_separates_adjacent_entries() {
    let mut transcript = TranscriptState::new(TranscriptId::from("attempt-a"));
    transcript.load(vec![
        transcript_entry("one", &["first"]),
        transcript_entry("two", &["second"]),
    ]);

    let lines: Vec<String> = transcript
        .logical_lines()
        .into_iter()
        .map(|line| line.text)
        .collect();
    // Each entry opens with its header line: here a bare marker.
    assert_eq!(lines, vec!["· ", "first", "", "· ", "second"]);
}

/// U7: the building blocks of the redesigned interface — key map, colour
/// roles, the chooser and the connection state. None of it needs a daemon.
mod foundations {
    use super::*;

    use narsor::tui::keymap::{
        self, bind, check_consistency, help_entries, hints, lookup, Action, Binding, Context, Key,
        Section, Stack,
    };

    fn press(code: KeyCode) -> KeyEvent {
        key(code)
    }

    mod key_map {
        use super::*;

        fn stack_keys(stack: impl Into<Stack>) -> Vec<String> {
            help_entries(stack)
                .iter()
                .flat_map(|entry| {
                    if entry.keys == "/" {
                        vec!["/".to_string()]
                    } else {
                        entry.keys.split('/').map(str::to_string).collect()
                    }
                })
                .collect()
        }

        fn step_conversation() -> Stack {
            Stack::layered(Context::StepConversation, Context::Details)
        }

        #[test]
        fn the_table_is_consistent() {
            assert_eq!(check_consistency(keymap::BINDINGS), Ok(()));
        }

        /// `N` and `E` open the editor of catalog sets in each panel of the
        /// view, and not under a question.
        #[test]
        fn n_and_e_open_the_set_editor_in_each_catalogue_panel() {
            for context in [
                Context::CatalogueSets,
                Context::CatalogueDetails,
                Context::CatalogueActions,
            ] {
                assert_eq!(
                    lookup(context, &press(KeyCode::Char('N'))),
                    Some(Action::NewSet),
                    "{context:?}"
                );
                assert_eq!(
                    lookup(context, &press(KeyCode::Char('E'))),
                    Some(Action::EditSet),
                    "{context:?}"
                );
            }
            for letter in ['N', 'E'] {
                let pressed = press(KeyCode::Char(letter));
                assert_eq!(lookup(Context::CatalogueConfirm, &pressed), None);
            }
        }

        #[test]
        fn shift_delete_clears_a_draft_only_with_shift_alone_and_only_in_the_panel() {
            let with = |modifiers| KeyEvent::new(KeyCode::Delete, modifiers);
            let panel = Stack::from(Context::Panel);
            assert_eq!(
                lookup(panel, &with(KeyModifiers::SHIFT)),
                Some(Action::ClearDraft)
            );
            for modifiers in [
                KeyModifiers::NONE,
                KeyModifiers::SHIFT | KeyModifiers::CONTROL,
                KeyModifiers::SHIFT | KeyModifiers::ALT,
            ] {
                assert_eq!(lookup(panel, &with(modifiers)), None, "{modifiers:?}");
            }
            assert!(stack_keys(panel).contains(&"Shift+Delete".to_string()));
            assert!(!stack_keys(Context::Form).contains(&"Shift+Delete".to_string()));
        }

        #[test]
        fn a_second_n_in_the_list_context_breaks_the_consistency_check() {
            let mut table: Vec<Binding> = keymap::BINDINGS.to_vec();
            table.push(bind(
                Context::List,
                Key::char('z'),
                Action::Quit,
                "",
                "a second meaning",
            ));
            let problems = check_consistency(&table).expect_err("a doubled key is refused");
            assert!(
                problems.iter().any(|problem| problem.contains("(list, z)")),
                "{problems:?}"
            );
        }

        /// R11: one action, one key. A second key for the cursor, as `j`
        /// was, is refused; so is a second key for the view menu outside
        /// the narrow `Esc` + `Alt+0` pair.
        #[test]
        fn a_second_key_for_one_action_breaks_the_consistency_check() {
            for (context, key, action) in [
                (Context::List, Key::char('j'), Action::Down),
                (Context::Details, Key::char('L'), Action::ActionMenu),
                (Context::List, Key::char('`'), Action::ViewMenu),
            ] {
                let mut table: Vec<Binding> = keymap::BINDINGS.to_vec();
                table.push(bind(context, key, action, "", "a second key"));
                let problems = check_consistency(&table).expect_err("a second key is refused");
                assert!(
                    problems
                        .iter()
                        .any(|problem| problem
                            .contains(&format!("{action:?} has more than one key"))),
                    "{action:?}: {problems:?}"
                );
            }
        }

        #[test]
        fn a_context_key_that_shadows_a_global_one_is_refused() {
            let mut table: Vec<Binding> = keymap::BINDINGS.to_vec();
            table.push(bind(
                Context::List,
                Key::char('q'),
                Action::Back,
                "",
                "shadow",
            ));
            assert!(check_consistency(&table).is_err());
        }

        /// R12: the arrows move and `Home` / `End` jump wherever a list or a
        /// reader has a cursor; the vim keys are gone.
        #[test]
        fn arrows_move_and_home_end_jump_in_every_main_context() {
            let axis = Stack::layered(Context::Axis, Context::Details);
            let history_axis = Stack::layered(Context::HistoryAxis, Context::HistoryDetails);
            let reading = Stack::layered(Context::Reading, Context::Details);
            let jumping: [Stack; 7] = [
                Context::List.into(),
                Context::QueueErrors.into(),
                Context::History.into(),
                axis,
                history_axis,
                step_conversation(),
                reading,
            ];
            let moving_only: [Stack; 7] = [
                Context::Menu.into(),
                Context::Panel.into(),
                Context::Repositories.into(),
                Context::Queues.into(),
                Context::QueueDetail.into(),
                Context::ViewMenu.into(),
                Stack::layered(Context::AgentConversation, Context::Details),
            ];
            for stack in jumping.iter().chain(&moving_only) {
                assert_eq!(
                    lookup(*stack, &press(KeyCode::Up)),
                    Some(Action::Up),
                    "{stack:?}"
                );
                assert_eq!(
                    lookup(*stack, &press(KeyCode::Down)),
                    Some(Action::Down),
                    "{stack:?}"
                );
                for gone in ['j', 'k', 'g', 'G', 'h', 'l'] {
                    assert!(
                        !matches!(
                            lookup(*stack, &press(KeyCode::Char(gone))),
                            Some(Action::Up | Action::Down | Action::Top | Action::Bottom)
                        ),
                        "{gone} still moves in {stack:?}"
                    );
                }
            }
            for stack in jumping {
                assert_eq!(
                    lookup(stack, &press(KeyCode::Home)),
                    Some(Action::Top),
                    "{stack:?}"
                );
                assert_eq!(
                    lookup(stack, &press(KeyCode::End)),
                    Some(Action::Bottom),
                    "{stack:?}"
                );
            }
            // A form keeps `Home` and `End` for the text.
            for code in [KeyCode::Home, KeyCode::End] {
                assert_eq!(lookup(Context::Form, &press(code)), None);
            }
        }

        /// R11, R15: help names one key per action, never `j/↓` or
        /// `Enter/→`.
        #[test]
        fn help_lists_each_action_with_one_key() {
            let axis = Stack::layered(Context::Axis, Context::Details);
            let reading = Stack::layered(Context::Reading, Context::Details);
            for (stack, action, keys) in [
                (Stack::from(Context::List), Action::Down, "↓"),
                (Stack::from(Context::List), Action::Top, "Home"),
                (Stack::from(Context::List), Action::NewTask, "N"),
                (Stack::from(Context::List), Action::ActionMenu, "."),
                (Stack::from(Context::List), Action::MoveUp, "+"),
                (Stack::from(Context::List), Action::ToggleMouse, "F5"),
                (Stack::from(Context::Details), Action::ActionMenu, "."),
                (Stack::from(Context::Details), Action::LoadMore, "m"),
                (Stack::from(Context::Menu), Action::Down, "↓"),
                (Stack::from(Context::History), Action::Top, "Home"),
                (axis, Action::EnterStep, "Enter"),
                (axis, Action::Top, "Home"),
                (step_conversation(), Action::LeaveStep, "Esc"),
                (step_conversation(), Action::Expand, "Enter"),
                (reading, Action::Expand, "Enter"),
            ] {
                let entries = help_entries(stack);
                let listed: Vec<&str> = entries
                    .iter()
                    .filter(|entry| entry.action == action)
                    .map(|entry| entry.keys.as_str())
                    .collect();
                assert_eq!(listed, [keys], "{action:?} in {stack:?}");
            }
            // The one allowed pair: `Esc` on the list, `Alt+0` everywhere (R8).
            let menu: Vec<String> = help_entries(Context::List)
                .into_iter()
                .filter(|entry| entry.action == Action::ViewMenu)
                .map(|entry| entry.keys)
                .collect();
            assert_eq!(menu, ["Esc", "Alt+0"]);
        }

        /// AE6, R14 at the level of the table: the removed keys mean nothing
        /// on the list.
        #[test]
        fn the_removed_keys_mean_nothing_on_the_list() {
            let ctrl = |code| KeyEvent::new(code, KeyModifiers::CONTROL);
            for event in [
                press(KeyCode::Char('j')),
                press(KeyCode::Char('k')),
                press(KeyCode::Char('n')),
                press(KeyCode::Char('h')),
                press(KeyCode::Char('l')),
                press(KeyCode::Char('g')),
                press(KeyCode::Char('G')),
                press(KeyCode::Char('H')),
                press(KeyCode::Char('R')),
                press(KeyCode::Char('A')),
                press(KeyCode::Char('O')),
                press(KeyCode::Char('C')),
                press(KeyCode::Char('M')),
                press(KeyCode::Char('P')),
                ctrl(KeyCode::Up),
                ctrl(KeyCode::Down),
                ctrl(KeyCode::Char('.')),
            ] {
                assert_eq!(lookup(Context::List, &event), None, "{event:?}");
            }
            let shifted = |character| KeyEvent::new(KeyCode::Char(character), KeyModifiers::SHIFT);
            for (event, action) in [
                (shifted('N'), Action::NewTask),
                (press(KeyCode::Char('N')), Action::NewTask),
                (press(KeyCode::Char('+')), Action::MoveUp),
                (press(KeyCode::Char('-')), Action::MoveDown),
                (press(KeyCode::F(5)), Action::ToggleMouse),
                (press(KeyCode::Char('f')), Action::FollowTask),
                // A removed key with a new meaning: the sign-in window, which
                // opens only where a sign-in can help.
                (press(KeyCode::Char('L')), Action::SignIn),
            ] {
                assert_eq!(lookup(Context::List, &event), Some(action), "{event:?}");
            }
        }

        /// Every text that names a key ("press X") gets one from the table.
        #[test]
        fn every_key_named_in_a_text_exists() {
            let tab_keys = Stack::layered(Context::Conductor, Context::Details);
            let mut named: Vec<(Stack, Action)> = vec![
                (Context::Details.into(), Action::RereadState),
                (Context::Details.into(), Action::RetrySend),
                (Context::Form.into(), Action::Submit),
                (Context::Form.into(), Action::Newline),
                (Context::Form.into(), Action::Cancel),
                (
                    Stack::layered(Context::AgentConversation, Context::Details),
                    Action::Follow,
                ),
                (
                    Stack::layered(Context::Axis, Context::Details),
                    Action::Follow,
                ),
                (Context::List.into(), Action::Help),
                (Context::List.into(), Action::Quit),
                (Context::List.into(), Action::ViewMenu),
            ];
            for action in [
                Action::Compose,
                Action::UndoDecision,
                Action::LoadMore,
                Action::PrevChat,
                Action::NextChat,
            ] {
                named.push((tab_keys, action));
            }
            for index in 0..4 {
                named.push((Context::ViewMenu.into(), Action::GoToView(index)));
            }
            for (stack, action) in named {
                let key = keymap::key_of(stack, action);
                assert!(
                    key.as_deref().is_some_and(|key| !key.is_empty()),
                    "{action:?} in {stack:?}: {key:?}"
                );
            }
        }

        #[test]
        fn the_panel_bar_offers_tab_enter_ctrl_j_and_esc() {
            let bar: Vec<String> = hints(Context::Panel)
                .into_iter()
                .map(|(keys, _)| keys)
                .collect();
            for expected in ["Tab/Shift+Tab", "Enter", "Ctrl+J", "Esc"] {
                assert!(
                    bar.iter().any(|keys| keys == expected),
                    "{expected}: {bar:?}"
                );
            }
        }

        #[test]
        fn help_agrees_with_the_handling_for_every_row() {
            for binding in keymap::BINDINGS {
                let event = binding.key.to_event();
                assert_eq!(
                    lookup(binding.context, &event),
                    Some(binding.action),
                    "({}, {}) must do what the table says",
                    binding.context.name(),
                    binding.key.display()
                );
                assert!(
                    stack_keys(binding.context).contains(&binding.key.display()),
                    "({}, {}) must be in the help",
                    binding.context.name(),
                    binding.key.display()
                );
            }
        }

        /// The keys of `content`, each key of a row on its own (`↑/↓` is
        /// two keys, `/` is one).
        fn content_keys(content: &keymap::HelpContent) -> Vec<String> {
            let split = |keys: &str| -> Vec<String> {
                if keys == "/" {
                    vec!["/".to_string()]
                } else {
                    keys.split('/').map(str::to_string).collect()
                }
            };
            content
                .rows()
                .flat_map(|row| split(&row.keys))
                .chain(content.everywhere.iter().flat_map(|(keys, _)| split(keys)))
                .collect()
        }

        /// The row of `content` that lists `key`.
        fn row_of<'a>(content: &'a keymap::HelpContent, key: &str) -> Option<&'a keymap::HelpRow> {
            content
                .rows()
                .find(|row| row.keys == key || row.keys.split('/').any(|one| one == key))
        }

        #[test]
        fn list_help_has_navigation_actions_and_the_global_keys_with_short_labels() {
            let content = keymap::help_content(Context::List, None, false, true);
            let section = |key: &str| {
                let row = row_of(&content, key).unwrap_or_else(|| panic!("{key}: {content:?}"));
                Section::ALL
                    .into_iter()
                    .find(|section| {
                        content
                            .here
                            .iter()
                            .any(|listed| listed.section == *section && listed.rows.contains(row))
                    })
                    .unwrap()
            };
            for key in ["↑/↓", "Home/End", "z", "/", "f", "Enter"] {
                assert_eq!(section(key), Section::Navigation, "{key}");
            }
            for key in [".", "N", "+/-"] {
                assert_eq!(section(key), Section::Actions, "{key}");
            }
            let everywhere: Vec<(&str, &str)> = content
                .everywhere
                .iter()
                .map(|(keys, label)| (keys.as_str(), *label))
                .collect();
            assert_eq!(
                everywhere,
                [
                    ("?", "help"),
                    ("q", "quit"),
                    ("Alt+0", "view menu"),
                    ("Alt+1", "Tasks"),
                    ("Alt+2", "History"),
                    ("Alt+3", "Automations"),
                    ("Alt+4", "Repositories"),
                    ("Alt+5", "Catalogue"),
                    ("Alt+6", "Egress"),
                    ("D", "dump logs"),
                    ("F5", "mouse off"),
                    ("L", "sign in"),
                ]
            );
            let off = keymap::help_content(Context::List, None, false, false);
            assert!(off.everywhere.contains(&("F5".to_string(), "mouse on")));
        }

        /// R1, R2, AE1–AE4: help lists only what acts at the focus, on the
        /// shown tab, and never a key twice.
        #[test]
        fn help_lists_each_key_once_with_the_meaning_that_acts() {
            use keymap::TabKeys;
            let agent = Stack::layered(Context::AgentConversation, Context::Details);
            let reading = Stack::layered(Context::Reading, Context::Details);
            let action_of = |content: &keymap::HelpContent, key: &str| {
                row_of(content, key).map(|row| row.actions.clone())
            };

            // AE1: the agent conversation, each key once, the conversation's.
            let content = keymap::help_content(agent, None, false, true);
            let keys = content_keys(&content);
            for (key, action) in [
                ("v", Action::NextConversationView),
                ("f", Action::Follow),
                ("r", Action::RawEntry),
                ("←", Action::NewerStep),
            ] {
                assert_eq!(
                    keys.iter().filter(|listed| *listed == key).count(),
                    1,
                    "{key}"
                );
                assert_eq!(action_of(&content, key).unwrap()[0], action, "{key}");
            }
            assert_eq!(keys.iter().filter(|listed| *listed == "→").count(), 1);

            // AE2: the step conversation's `r` is the entry source only.
            let content = keymap::help_content(step_conversation(), None, false, true);
            assert_eq!(action_of(&content, "r"), Some(vec![Action::RawEntry]));
            assert!(content
                .rows()
                .all(|row| !row.actions.contains(&Action::RetrySend)));

            // R1 with R4: RAW hides the layer's `r`, and the details' `r` does
            // not come back from under it.
            for stack in [step_conversation(), agent] {
                let content = keymap::help_content(stack, None, true, true);
                assert_eq!(action_of(&content, "r"), None, "{stack:?}");
                assert!(content.rows().all(|row| {
                    !row.actions
                        .iter()
                        .any(|action| matches!(action, Action::Expand | Action::RawAll))
                }));
            }

            // AE3: the conductor's and the state's keys only on their tab.
            let conductor = Stack::layered(Context::Conductor, Context::Details);
            for (stack, tab, present, absent) in [
                (reading, None, &[][..], &["c", "u", "m", "Ctrl+R", "←"][..]),
                (
                    conductor,
                    Some(TabKeys::Conductor),
                    &["Tab/Shift+Tab", "u", "m", "←/→"][..],
                    &["c", "Ctrl+R"][..],
                ),
                (
                    reading,
                    Some(TabKeys::State),
                    &["Ctrl+R"][..],
                    &["c", "u", "m"][..],
                ),
            ] {
                let content = keymap::help_content(stack, tab, false, true);
                for key in present {
                    assert!(row_of(&content, key).is_some(), "{key} on {tab:?}");
                }
                for key in absent {
                    assert!(row_of(&content, key).is_none(), "{key} on {tab:?}");
                }
                assert!(content.rows().all(|row| {
                    !row.description.contains("Conductor tab")
                        && !row.description.contains("State tab")
                }));
            }

            // AE4: the queue keys whatever the task's state.
            assert!(row_of(&keymap::help_content(reading, None, false, true), "+/-").is_some());
        }

        /// R1 over the whole table: in every stack and on every tab a key is
        /// listed once, and what it is listed with is what it does.
        #[test]
        fn every_listed_key_is_listed_once_and_does_what_help_says() {
            let tabs = [
                None,
                Some(keymap::TabKeys::Conductor),
                Some(keymap::TabKeys::State),
            ];
            for stack in Stack::all() {
                for tab in tabs {
                    let content = keymap::help_content(stack, tab, false, true);
                    let mut keys = content_keys(&content);
                    let all = keys.len();
                    keys.sort();
                    keys.dedup();
                    assert_eq!(keys.len(), all, "{stack:?} on {tab:?}: {content:?}");
                    for row in content.rows() {
                        for binding in keymap::BINDINGS.iter().filter(|binding| {
                            binding.context == row.context && row.actions.contains(&binding.action)
                        }) {
                            assert_eq!(
                                lookup(stack, &binding.key.to_event()),
                                Some(binding.action),
                                "{stack:?}: {row:?}"
                            );
                        }
                    }
                }
            }
        }

        /// R7, R8: where nothing global is inherited there is no
        /// "everywhere" block; opposite keys share one row.
        #[test]
        fn forms_have_no_everywhere_block_and_opposite_keys_share_a_row() {
            for context in [Context::Form, Context::FormConfirm, Context::ViewMenu] {
                assert!(keymap::help_content(context, None, false, true)
                    .everywhere
                    .is_empty());
            }
            let menu = keymap::help_content(Context::ViewMenu, None, false, true);
            assert!(row_of(&menu, "q").is_some() && row_of(&menu, "Alt+1").is_some());
            let opening = keymap::help_content(Context::Global, None, false, true);
            assert!(opening.here.is_empty() && opening.everywhere.len() == 12);

            let axis = keymap::help_content(
                Stack::layered(Context::Axis, Context::Details),
                None,
                false,
                true,
            );
            let row = row_of(&axis, "↑/↓").expect("one row for both arrows");
            assert_eq!(row.description, "previous step / next step");
            assert!(row_of(&axis, "Home/End").is_some());
            assert!(row_of(&axis, "[/]").is_some());
            // A pair is joined only when both of it are listed.
            let lone = [bind(
                Context::List,
                Key::code(KeyCode::Down),
                Action::Down,
                "",
                "down",
            )];
            let content = keymap::help_content_in(&lone, Context::List, None, false, true);
            assert_eq!(content.rows().next().unwrap().keys, "↓");
        }

        #[test]
        fn every_global_key_has_a_short_label() {
            for binding in keymap::BINDINGS
                .iter()
                .filter(|binding| binding.context == Context::Global)
            {
                assert!(
                    keymap::everywhere_label(binding.action, true).is_some(),
                    "{binding:?}"
                );
            }
        }

        /// The help window takes every key itself: it inherits no global key.
        #[test]
        fn the_help_window_inherits_no_global_key() {
            assert_eq!(
                Stack::from(Context::Help).scopes().collect::<Vec<_>>(),
                [Context::Help]
            );
        }

        #[test]
        fn the_details_name_brackets_as_the_tabs() {
            let entries = help_entries(Context::Details);
            let tabs = entries
                .iter()
                .find(|entry| entry.keys == "[")
                .expect("[ is in the help of the details");
            assert_eq!(tabs.label, "tabs");
            assert!(entries.iter().any(|entry| entry.keys == "]"));
            for context in [Context::Details, Context::HistoryDetails, Context::History] {
                assert_eq!(
                    lookup(context, &press(KeyCode::Char(']'))),
                    Some(Action::NextTab)
                );
                assert_eq!(lookup(context, &press(KeyCode::Right)), None, "{context:?}");
            }
        }

        #[test]
        fn every_stack_has_its_layer_first_then_its_base_then_the_global_keys() {
            for stack in Stack::LAYERED {
                assert!(stack.layer.is_some_and(Context::is_layer), "{stack:?}");
                let expected = if matches!(
                    stack.layer,
                    Some(Context::AgentConversation | Context::Conductor)
                ) {
                    vec![
                        stack.layer.unwrap(),
                        Context::Reading,
                        stack.base,
                        Context::Global,
                    ]
                } else {
                    vec![stack.layer.unwrap(), stack.base, Context::Global]
                };
                assert_eq!(stack.scopes().collect::<Vec<_>>(), expected);
                assert_eq!(
                    lookup(stack, &press(KeyCode::Char('?'))),
                    Some(Action::Help)
                );
                let (key, action) = match stack.base {
                    Context::Repositories => (KeyCode::Down, Action::Down),
                    _ => (KeyCode::Char(']'), Action::NextTab),
                };
                assert_eq!(
                    lookup(stack, &press(key)),
                    Some(action),
                    "{stack:?}: the base's keys work under every layer"
                );
            }
            assert!(Stack::all().all(|stack| !stack.base.is_layer()));
            assert_eq!(
                Stack::from(Context::Form).scopes().collect::<Vec<_>>(),
                [Context::Form]
            );
        }

        #[test]
        fn the_axis_bar_enters_the_step_and_does_not_expand() {
            let axis = Stack::layered(Context::Axis, Context::Details);
            let bar = hints(axis);
            assert_eq!(bar[0], ("Esc".to_string(), "list"), "{bar:?}");
            assert!(
                bar.iter()
                    .any(|(keys, label)| keys == "Enter" && *label == "step conversation"),
                "{bar:?}"
            );
            assert!(bar.iter().all(|(_, label)| *label != "expand"), "{bar:?}");
            assert_eq!(
                lookup(axis, &press(KeyCode::Char('f'))),
                Some(Action::Follow)
            );
            for code in [KeyCode::PageDown, KeyCode::PageUp, KeyCode::Char(' ')] {
                assert_eq!(lookup(axis, &press(code)), None, "{code:?} reads a step");
            }
            // `v` switches the axis rows here and, in the history, too; in a
            // step's conversation it stays the next conversation view.
            assert_eq!(
                lookup(axis, &press(KeyCode::Char('v'))),
                Some(Action::ToggleAxisRows)
            );
            assert_eq!(
                lookup(
                    Stack::layered(Context::HistoryAxis, Context::HistoryDetails),
                    &press(KeyCode::Char('v'))
                ),
                Some(Action::ToggleAxisRows)
            );
            assert_eq!(
                lookup(step_conversation(), &press(KeyCode::Char('v'))),
                Some(Action::NextConversationView)
            );
        }

        #[test]
        fn the_step_conversation_reads_and_goes_back_to_the_axis() {
            let bar = hints(step_conversation());
            assert_eq!(bar[0], ("Esc".to_string(), "timeline"), "{bar:?}");
            let keys = stack_keys(step_conversation());
            for expected in ["PgUp", "PgDn", "v", "r", "Enter", "↓", "Home", "End"] {
                assert!(
                    keys.iter().any(|key| key == expected),
                    "{expected}: {keys:?}"
                );
            }
            assert!(!keys.iter().any(|key| key == "f"), "{keys:?}");
            assert_eq!(
                lookup(step_conversation(), &press(KeyCode::Esc)),
                Some(Action::LeaveStep),
                "the layer's Esc is the only one in the stack"
            );
            assert_eq!(
                lookup(step_conversation(), &press(KeyCode::Char('f'))),
                None
            );
        }

        #[test]
        fn the_history_has_the_same_layers_without_the_tasks_actions_or_following() {
            for layer in [Context::HistoryAxis, Context::Reading] {
                let stack = Stack::layered(layer, Context::HistoryDetails);
                let keys = stack_keys(stack);
                for task_only in ["p", "x", "t", "s", "a", ".", "m", "c", "w"] {
                    assert!(
                        !keys.iter().any(|key| key == task_only),
                        "{task_only} in {stack:?}: {keys:?}"
                    );
                }
            }
            let axis = Stack::layered(Context::HistoryAxis, Context::HistoryDetails);
            assert!(!stack_keys(axis).iter().any(|key| key == "f"));
            // The steps of an archived run can be picked, but none opens.
            for code in [KeyCode::Enter, KeyCode::Right] {
                assert_eq!(lookup(axis, &press(code)), None, "{code:?}");
            }
        }

        #[test]
        fn a_key_in_a_layer_and_in_its_base_breaks_the_consistency_check() {
            let mut table: Vec<Binding> = keymap::BINDINGS.to_vec();
            table.push(bind(
                Context::Details,
                Key::char('v'),
                Action::Comment,
                "",
                "a second meaning",
            ));
            let problems = check_consistency(&table).expect_err("a shadowed key is refused");
            assert!(
                problems
                    .iter()
                    .any(|problem| problem == "(reading, v) shadows (details, v)"),
                "{problems:?}"
            );
        }

        #[test]
        fn global_keys_work_where_context_inherits_them_and_not_in_forms() {
            let help = press(KeyCode::Char('?'));
            assert_eq!(lookup(Context::List, &help), Some(Action::Help));
            assert_eq!(lookup(Context::Details, &help), Some(Action::Help));
            assert_eq!(lookup(Context::Form, &help), None, "a form types a ?");
            assert_eq!(lookup(Context::Form, &press(KeyCode::Char('q'))), None);
        }

        #[test]
        fn digits_pick_and_shift_is_ignored_for_letters() {
            assert_eq!(
                lookup(Context::Panel, &press(KeyCode::Char('3'))),
                Some(Action::Pick)
            );
            assert_eq!(keymap::digit_of(&press(KeyCode::Char('3'))), Some(3));
            assert_eq!(keymap::digit_of(&press(KeyCode::Char('0'))), None);
        }

        #[test]
        fn every_context_has_keys_and_the_move_and_menu_shortcuts_exist() {
            for context in Context::ALL {
                assert!(
                    keymap::BINDINGS
                        .iter()
                        .any(|binding| binding.context == context),
                    "{} has no keys",
                    context.name()
                );
            }
            // The queue order has only `+`/`-`; `m` reads on in the Conductor tab.
            assert_eq!(lookup(Context::Menu, &press(KeyCode::Char('m'))), None);
            assert_eq!(
                lookup(Context::Details, &press(KeyCode::Char('m'))),
                Some(Action::LoadMore)
            );
            for context in [Context::Details, Context::Menu] {
                assert_eq!(
                    lookup(context, &press(KeyCode::Char('o'))),
                    Some(Action::OpenLink),
                    "o in {}",
                    context.name()
                );
                for code in [KeyCode::Up, KeyCode::Down] {
                    assert_eq!(
                        lookup(context, &KeyEvent::new(code, KeyModifiers::CONTROL)),
                        None,
                        "Ctrl+{code:?} in {}",
                        context.name()
                    );
                }
            }
            assert_eq!(
                lookup(Context::Details, &press(KeyCode::Char('l'))),
                None,
                "l no longer reads further entries"
            );
            for context in [Context::List, Context::Details] {
                assert_eq!(
                    lookup(context, &press(KeyCode::Char('.'))),
                    Some(Action::ActionMenu),
                    "the panel in {}",
                    context.name()
                );
                for removed in ['p', 'x', 't', 's', 'a', 'K', 'J'] {
                    assert_eq!(
                        lookup(context, &press(KeyCode::Char(removed))),
                        None,
                        "{removed} has no meaning in {}",
                        context.name()
                    );
                }
            }
        }
    }

    mod chooser_state {
        use super::*;

        use narsor::tui::chooser::{
            Chooser, ChooserAction, ChooserField, ChooserFocus, ChooserItem,
        };

        fn alt_enter() -> KeyEvent {
            KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT)
        }

        fn type_text(chooser: &mut Chooser, text: &str) {
            for character in text.chars() {
                chooser.on_key(press(KeyCode::Char(character)));
            }
        }

        fn review_chooser() -> Chooser {
            Chooser::new(vec![
                ChooserItem::new("approved", "Akceptuje wynik."),
                ChooserItem::new("revise", "Zwraca do agenta.")
                    .resuming("plan")
                    .recommended()
                    .with_field(ChooserField::multiline("comment").required()),
            ])
        }

        fn ctrl_j() -> KeyEvent {
            KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL)
        }

        fn focused_comment(chooser: &mut Chooser) {
            chooser.on_key(press(KeyCode::Enter));
            assert_eq!(chooser.focus(), ChooserFocus::Fields);
        }

        /// One entry with `field`, the keys in it.
        fn typing_into(field: ChooserField) -> Chooser {
            let mut chooser =
                Chooser::new(vec![ChooserItem::new("go", "Start.").with_field(field)]);
            chooser.enter_fields();
            assert!(chooser.is_typing());
            chooser
        }

        fn pasted(field: ChooserField, text: &str) -> ChooserField {
            let mut chooser = typing_into(field);
            chooser.paste(text);
            chooser.fields_of(0)[0].clone()
        }

        fn shift_delete() -> KeyEvent {
            KeyEvent::new(KeyCode::Delete, KeyModifiers::SHIFT)
        }

        #[test]
        fn shift_delete_empties_only_the_field_with_the_keys_in_a_chooser_that_opts_in() {
            let mut chooser = Chooser::new(vec![ChooserItem::new("go", "Start.")
                .with_field(ChooserField::text("first"))
                .with_field(ChooserField::text("second"))])
            .clearing_drafts();
            chooser.enter_fields();
            type_text(&mut chooser, "one");
            chooser.on_key(press(KeyCode::Down));
            type_text(&mut chooser, "two");
            assert_eq!(chooser.on_key(shift_delete()), ChooserAction::Cleared);
            assert_eq!(chooser.fields_of(0)[0].value(), "one");
            assert_eq!(chooser.fields_of(0)[1].value(), "");
            assert!(chooser.is_typing(), "the field keeps the keys");
            // Nothing is left to clear: no action, no notice.
            assert_eq!(chooser.on_key(shift_delete()), ChooserAction::None);
        }

        #[test]
        fn shift_delete_with_shared_fields_clears_the_note_and_keeps_the_highlight() {
            let mut chooser = Chooser::new(vec![
                ChooserItem::new("approved", "Akceptuje.")
                    .with_field(ChooserField::multiline("comment")),
                ChooserItem::new("revise", "Zwraca.")
                    .with_field(ChooserField::multiline("comment")),
            ])
            .sharing_fields()
            .clearing_drafts();
            chooser.on_key(press(KeyCode::Down));
            chooser.enter_fields();
            type_text(&mut chooser, "uwaga");
            assert_eq!(chooser.on_key(shift_delete()), ChooserAction::Cleared);
            assert_eq!(chooser.fields_of(1)[0].value(), "");
            assert_eq!(chooser.selected(), 1, "the highlight stays");

            chooser.leave_fields();
            assert_eq!(chooser.on_key(shift_delete()), ChooserAction::None);
        }

        #[test]
        fn shift_delete_leaves_a_proposed_value_and_a_chooser_that_does_not_opt_in() {
            let mut proposing = Chooser::new(vec![ChooserItem::new("go", "Start.")
                .with_field(ChooserField::text("name").proposed("suggested"))])
            .clearing_drafts();
            proposing.enter_fields();
            assert_eq!(proposing.on_key(shift_delete()), ChooserAction::None);
            assert_eq!(proposing.fields_of(0)[0].value(), "suggested");

            // Without the opt-in the key is the edit it was: `Delete`.
            let mut plain = typing_into(ChooserField::text("name"));
            type_text(&mut plain, "abc");
            plain.on_key(press(KeyCode::Left));
            plain.on_key(press(KeyCode::Left));
            assert_eq!(plain.on_key(shift_delete()), ChooserAction::None);
            assert_eq!(plain.fields_of(0)[0].value(), "ac");
        }

        #[test]
        fn plain_delete_removes_one_character_even_where_shift_delete_clears() {
            let mut chooser = Chooser::new(vec![
                ChooserItem::new("go", "Start.").with_field(ChooserField::text("name"))
            ])
            .clearing_drafts();
            chooser.enter_fields();
            type_text(&mut chooser, "abc");
            chooser.on_key(press(KeyCode::Left));
            chooser.on_key(press(KeyCode::Left));
            chooser.on_key(press(KeyCode::Delete));
            assert_eq!(chooser.fields_of(0)[0].value(), "ac");
        }

        #[test]
        fn shift_delete_does_nothing_while_the_send_confirmation_is_open() {
            let mut chooser = Chooser::new(vec![ChooserItem::new("go", "Start.")
                .with_field(ChooserField::multiline("text").required())])
            .confirming_submit()
            .clearing_drafts();
            chooser.enter_fields();
            type_text(&mut chooser, "keep");
            chooser.on_key(press(KeyCode::Enter));
            assert!(chooser.is_confirming());
            assert_eq!(chooser.on_key(shift_delete()), ChooserAction::None);
            assert!(chooser.is_confirming());
            chooser.on_key(press(KeyCode::Esc));
            assert!(!chooser.is_confirming());
            assert_eq!(chooser.fields_of(0)[0].value(), "keep");
        }

        #[test]
        fn a_paste_of_lines_stays_lines_with_the_cursor_after_it_and_sends_nothing() {
            let mut chooser = typing_into(ChooserField::multiline("prompt").required());
            assert!(chooser.paste("a\nb\nc"));
            let field = &chooser.fields_of(0)[0];
            assert_eq!(field.value(), "a\nb\nc");
            assert_eq!(field.cursor(), 5);
            assert_eq!(chooser.focus(), ChooserFocus::Fields);
            assert!(
                matches!(
                    chooser.on_key(press(KeyCode::Enter)),
                    ChooserAction::Submit(_)
                ),
                "Enter after a paste still sends"
            );
        }

        #[test]
        fn carriage_returns_in_a_paste_are_one_new_line_each() {
            let multiline = || ChooserField::multiline("prompt");
            assert_eq!(pasted(multiline(), "a\r\nb\r\nc").value(), "a\nb\nc");
            assert_eq!(pasted(multiline(), "a\rb").value(), "a\nb");
        }

        #[test]
        fn a_paste_into_a_one_line_field_has_spaces_for_line_breaks() {
            assert_eq!(
                pasted(ChooserField::text("ticket"), "ABC-123\n").value(),
                "ABC-123 "
            );
            assert_eq!(
                pasted(ChooserField::text("ticket"), "x\r\ny").value(),
                "x y"
            );
        }

        #[test]
        fn a_paste_goes_in_at_the_cursor_counted_in_characters() {
            let mut chooser = typing_into(ChooserField::multiline("prompt").with_value("ab"));
            chooser.on_key(press(KeyCode::Left));
            chooser.paste("XY");
            assert_eq!(chooser.fields_of(0)[0].value(), "aXYb");
            assert_eq!(chooser.fields_of(0)[0].cursor(), 3);

            let mut chooser = typing_into(ChooserField::text("name").with_value("zażółć"));
            for _ in 0..4 {
                chooser.on_key(press(KeyCode::Left));
            }
            chooser.paste("🦀ę");
            assert_eq!(chooser.fields_of(0)[0].value(), "za🦀ężółć");
            assert_eq!(chooser.fields_of(0)[0].cursor(), 4);
        }

        #[test]
        fn a_paste_keeps_tabs_and_drops_escapes_and_control_characters() {
            assert_eq!(pasted(ChooserField::text("t"), "a\tb").value(), "a\tb");
            assert_eq!(
                pasted(ChooserField::multiline("t"), "\x1b[31mred\x1b[0m\x07!\x00").value(),
                "red!"
            );
        }

        #[test]
        fn a_broken_escape_in_a_paste_takes_no_pasted_text_with_it() {
            let multiline = || ChooserField::multiline("t");
            assert_eq!(
                pasted(multiline(), "line1\x1b\nline2").value(),
                "line1\nline2",
                "a lone ESC keeps the line break after it"
            );
            assert_eq!(pasted(multiline(), "a\x1bż").value(), "aż");
            assert_eq!(
                pasted(multiline(), "log\x1b]0;tytuł\nreszta logu").value(),
                "log\nreszta logu",
                "a cut-off OSC ends at the line break"
            );
            assert_eq!(
                pasted(multiline(), "a\x1b]8;;http://x\x1b\\b").value(),
                "ab",
                "an OSC ended by ST leaves no backslash"
            );
            assert_eq!(
                pasted(multiline(), "\x1b[12, 34\nfoo").value(),
                "\nfoo",
                "a cut-off CSI stops at the line break; the next line stays whole"
            );
            assert_eq!(pasted(multiline(), "\x1bcok").value(), "cok");
            assert_eq!(pasted(multiline(), "\x1bMok").value(), "ok");
        }

        #[test]
        fn a_paste_drops_what_the_field_would_not_show() {
            assert_eq!(
                pasted(
                    ChooserField::multiline("t"),
                    "a\u{200b}b\u{202e}c\u{feff}d\u{e0041}e"
                )
                .value(),
                "abcde"
            );
            assert_eq!(
                pasted(ChooserField::multiline("t"), "a\u{2028}b\u{2029}c\u{85}d").value(),
                "a\nb\nc\nd",
                "the Unicode line breaks are new lines"
            );
            assert_eq!(
                pasted(ChooserField::text("t"), "word\u{2028}word").value(),
                "word word"
            );
        }

        #[test]
        fn a_number_field_takes_only_digits_and_a_choice_takes_no_paste() {
            assert_eq!(
                pasted(ChooserField::integer("count"), "4a2\n").value(),
                "42"
            );
            let mut chooser = Chooser::new(vec![ChooserItem::new("go", "Start.")
                .with_field(ChooserField::select("mode", vec!["a".into(), "b".into()]))]);
            chooser.enter_fields();
            assert_eq!(chooser.focus(), ChooserFocus::Fields);
            assert!(!chooser.paste("b"));
            assert_eq!(chooser.fields_of(0)[0].value(), "a");
        }

        #[test]
        fn an_empty_paste_or_one_of_control_characters_changes_nothing() {
            let field = ChooserField::text("x").proposed("v");
            let mut chooser = typing_into(field);
            assert!(!chooser.paste(""));
            assert!(!chooser.paste("\x1b[0m\x07"));
            let field = &chooser.fields_of(0)[0];
            assert_eq!(field.value(), "v");
            assert!(field.is_proposed());
        }

        #[test]
        fn a_paste_clears_the_proposal_mark_and_the_complaint() {
            let mut chooser = typing_into(ChooserField::text("x").proposed("v"));
            assert!(chooser.set_field_error(0, "x", "zła wartość"));
            assert!(chooser.paste("w"));
            let field = &chooser.fields_of(0)[0];
            assert_eq!(field.value(), "vw");
            assert!(!field.is_proposed());
            assert_eq!(field.error(), None);
        }

        #[test]
        fn a_paste_with_the_keys_on_the_list_changes_nothing() {
            let mut chooser = review_chooser().selecting(1);
            assert_eq!(chooser.focus(), ChooserFocus::Actions);
            assert!(!chooser.paste("q\n"));
            assert_eq!(chooser.fields_of(1)[0].value(), "");
            assert_eq!(chooser.selected(), 1);
        }

        #[test]
        fn enter_walks_action_fields_and_submits_from_the_last_one() {
            let mut chooser = Chooser::new(vec![ChooserItem::new("change", "Zmienia zadanie.")
                .with_field(ChooserField::text("title").required())
                .with_field(ChooserField::multiline("reason").required())]);
            focused_comment(&mut chooser);
            type_text(&mut chooser, "Tytuł");
            assert_eq!(chooser.on_key(press(KeyCode::Enter)), ChooserAction::None);
            type_text(&mut chooser, "Powód");
            match chooser.on_key(press(KeyCode::Enter)) {
                ChooserAction::Submit(submission) => assert_eq!(
                    submission.values,
                    vec![
                        ("title".to_string(), "Tytuł".to_string()),
                        ("reason".to_string(), "Powód".to_string())
                    ]
                ),
                other => panic!("expected the last field to submit, got {other:?}"),
            }
        }

        #[test]
        fn vertical_arrows_move_the_cursor_between_multiline_rows() {
            let mut chooser = Chooser::new(vec![ChooserItem::new("change", "Zmienia zadanie.")
                .with_field(ChooserField::text("title"))
                .with_field(ChooserField::multiline("reason").required())
                .with_field(ChooserField::multiline("follow_up"))])
            .with_inputs_layout();
            focused_comment(&mut chooser);
            // The focus starts on the first field, `title`.
            chooser.on_key(press(KeyCode::Down));
            type_text(&mut chooser, "abc");
            chooser.on_key(ctrl_j());
            type_text(&mut chooser, "def");
            chooser.on_key(press(KeyCode::Up));
            type_text(&mut chooser, "X");
            assert_eq!(chooser.fields_of(0)[1].value(), "abcX\ndef");
            chooser.on_key(press(KeyCode::Down));
            type_text(&mut chooser, "Y");
            assert_eq!(chooser.fields_of(0)[1].value(), "abcX\ndefY");
            // On the last row the first press only goes to the end; the
            // second leaves for the next field.
            chooser.on_key(press(KeyCode::Down));
            chooser.on_key(press(KeyCode::Down));
            type_text(&mut chooser, "Z");
            assert_eq!(chooser.fields_of(0)[2].value(), "Z");
            assert_eq!(chooser.fields_of(0)[0].value(), "");
        }

        #[test]
        fn up_from_the_second_short_field_moves_to_the_first_field() {
            let mut chooser = Chooser::new(vec![ChooserItem::new("change", "Zmienia zadanie.")
                .with_field(ChooserField::text("title"))
                .with_field(ChooserField::text("ticket"))])
            .with_inputs_layout();
            focused_comment(&mut chooser);
            chooser.on_key(press(KeyCode::Down));
            chooser.on_key(press(KeyCode::Up));
            type_text(&mut chooser, "tytuł");
            assert_eq!(chooser.fields_of(0)[0].value(), "tytuł");
            assert_eq!(chooser.fields_of(0)[1].value(), "");
        }

        #[test]
        fn ctrl_j_is_a_new_line_in_every_terminal_and_does_not_send() {
            keymap::override_modifiers_distinguished(Some(false));
            let mut chooser = review_chooser().selecting(1);
            focused_comment(&mut chooser);
            type_text(&mut chooser, "a");
            assert_eq!(chooser.on_key(ctrl_j()), ChooserAction::None);
            type_text(&mut chooser, "b");
            assert_eq!(chooser.fields_of(1)[0].value(), "a\nb");
        }

        #[test]
        fn shift_enter_and_alt_enter_are_a_new_line_never_a_send() {
            let mut chooser = review_chooser().selecting(1);
            focused_comment(&mut chooser);
            type_text(&mut chooser, "a");
            let shift = KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT);
            assert_eq!(chooser.on_key(shift), ChooserAction::None);
            assert_eq!(chooser.on_key(alt_enter()), ChooserAction::None);
            assert_eq!(chooser.fields_of(1)[0].value(), "a\n\n");
            assert!(
                matches!(
                    chooser.on_key(press(KeyCode::Enter)),
                    ChooserAction::Submit(_)
                ),
                "a plain Enter still sends"
            );
        }

        #[test]
        fn a_form_of_inputs_starts_on_the_first_field_and_esc_goes_back_to_the_list() {
            let mut chooser = Chooser::new(vec![ChooserItem::new("ship", "Wysyła.")
                .with_field(ChooserField::text("ticket"))
                .with_field(ChooserField::multiline("notes"))
                .with_field(ChooserField::multiline("prompt").required())])
            .with_inputs_layout();
            assert_eq!(chooser.on_key(press(KeyCode::Enter)), ChooserAction::None);
            // The focus starts on the first field from the top (R9).
            type_text(&mut chooser, "t");
            assert_eq!(chooser.fields_of(0)[0].value(), "t");
            // Short fields come first in the walk; a multi-line field lets
            // go on the second arrow in a row.
            chooser.on_key(press(KeyCode::Down));
            chooser.on_key(press(KeyCode::Down));
            chooser.on_key(press(KeyCode::Down));
            type_text(&mut chooser, "p");
            assert_eq!(chooser.fields_of(0)[2].value(), "p");
            chooser.on_key(press(KeyCode::Backspace));
            assert_eq!(chooser.on_key(press(KeyCode::Esc)), ChooserAction::None);
            assert_eq!(chooser.focus(), ChooserFocus::Actions);
            assert_eq!(chooser.on_key(press(KeyCode::Esc)), ChooserAction::Cancel);
        }

        #[test]
        fn ctrl_j_in_a_one_line_or_choice_field_changes_nothing() {
            let mut chooser = Chooser::new(vec![ChooserItem::new("go", "Start.")
                .with_field(ChooserField::text("title").required())
                .with_field(ChooserField::integer("count"))
                .with_field(ChooserField::select("mode", vec!["a".into(), "b".into()]))]);
            focused_comment(&mut chooser);
            type_text(&mut chooser, "x");
            for _ in 0..3 {
                assert_eq!(chooser.on_key(ctrl_j()), ChooserAction::None);
                chooser.on_key(press(KeyCode::Down));
            }
            let fields = chooser.fields_of(0);
            assert_eq!(fields[0].value(), "x", "no `j`, no new line");
            assert_eq!(fields[1].value(), "");
            assert_eq!(fields[2].value(), fields[2].value().trim());
        }

        #[test]
        fn the_bar_promises_only_the_new_line_keys_the_terminal_delivers() {
            let bar = |distinguished| {
                keymap::override_modifiers_distinguished(Some(distinguished));
                hints(Context::Panel)
                    .into_iter()
                    .map(|(keys, _)| keys)
                    .collect::<Vec<_>>()
                    .join(" ")
            };
            let plain = bar(false);
            assert!(plain.contains("Ctrl+J"), "{plain}");
            assert!(
                !plain.contains("Shift+Enter") && !plain.contains("Alt+Enter"),
                "{plain}"
            );
            let extended = bar(true);
            assert!(
                extended.contains("Ctrl+J/Shift+Enter/Alt+Enter"),
                "{extended}"
            );
            keymap::override_modifiers_distinguished(None);
        }

        #[test]
        fn fields_keep_their_values_when_the_action_changes_and_comes_back() {
            let mut chooser = review_chooser().selecting(1);
            assert_eq!(chooser.on_key(press(KeyCode::Enter)), ChooserAction::None);
            assert_eq!(
                chooser.focus(),
                ChooserFocus::Fields,
                "required field: Enter goes to it"
            );
            type_text(&mut chooser, "migracja");
            chooser.on_key(alt_enter());
            type_text(&mut chooser, "orders");

            for _ in 0..15 {
                chooser.on_key(press(KeyCode::Left));
            }
            // At the start of the text the first press only arms the edge.
            chooser.on_key(press(KeyCode::Up));
            assert_eq!(chooser.focus(), ChooserFocus::Fields);
            chooser.on_key(press(KeyCode::Up));
            assert_eq!(chooser.focus(), ChooserFocus::Actions);
            chooser.on_key(press(KeyCode::Up));
            assert_eq!(chooser.selected(), 0);
            chooser.on_key(press(KeyCode::Char('2')));
            assert_eq!(chooser.selected(), 1);

            assert_eq!(chooser.fields_of(1)[0].value(), "migracja\norders");
        }

        #[test]
        fn digit_beyond_the_list_changes_nothing() {
            let mut chooser = review_chooser();
            chooser.on_key(press(KeyCode::Char('3')));
            assert_eq!(chooser.selected(), 0);
            chooser.on_key(press(KeyCode::Char('2')));
            assert_eq!(chooser.selected(), 1);
            chooser.on_key(press(KeyCode::Char('3')));
            assert_eq!(
                chooser.selected(),
                1,
                "3 with two actions leaves the choice"
            );
            chooser.on_key(press(KeyCode::Char('9')));
            assert_eq!(chooser.selected(), 1);
        }

        #[test]
        fn enter_sends_an_action_without_required_fields() {
            let mut chooser = review_chooser();
            match chooser.on_key(press(KeyCode::Enter)) {
                ChooserAction::Submit(submission) => {
                    assert_eq!(submission.index, 0);
                    assert_eq!(submission.label, "approved");
                    assert!(submission.values.is_empty());
                }
                other => panic!("expected a submission, got {other:?}"),
            }
        }

        #[test]
        fn enter_sends_an_action_with_only_optional_fields() {
            let mut chooser =
                Chooser::new(vec![ChooserItem::new("accept", "Akceptuje.")
                    .with_field(ChooserField::text("comment"))]);
            assert!(matches!(
                chooser.on_key(press(KeyCode::Enter)),
                ChooserAction::Submit(_)
            ));
        }

        #[test]
        fn a_required_field_blocks_the_send_with_a_complaint_on_the_field() {
            let mut chooser = review_chooser().selecting(1);
            chooser.on_key(press(KeyCode::Enter));
            assert_eq!(chooser.on_key(press(KeyCode::Enter)), ChooserAction::None);
            assert!(chooser.fields_of(1)[0]
                .error()
                .is_some_and(|error| error.contains("comment")));

            type_text(&mut chooser, "poprawić");
            assert_eq!(chooser.fields_of(1)[0].error(), None, "typing clears it");
            match chooser.on_key(press(KeyCode::Enter)) {
                ChooserAction::Submit(submission) => {
                    assert_eq!(
                        submission.values,
                        vec![("comment".to_string(), "poprawić".to_string())]
                    );
                }
                other => panic!("expected a submission, got {other:?}"),
            }
        }

        #[test]
        fn typing_in_a_field_is_not_a_command_and_q_is_text() {
            let mut chooser = review_chooser().selecting(1);
            assert!(!chooser.is_typing());
            chooser.on_key(press(KeyCode::Enter));
            assert!(chooser.is_typing());
            type_text(&mut chooser, "q?j1");
            assert_eq!(chooser.fields_of(1)[0].value(), "q?j1");
            assert_eq!(chooser.selected(), 1, "j and 1 were text, not navigation");
        }

        #[test]
        fn an_unavailable_action_reports_its_reason() {
            let mut chooser = Chooser::new(vec![
                ChooserItem::new("pauza", "Wstrzymuje.").unavailable("zadanie jest w kolejce")
            ]);
            assert_eq!(
                chooser.on_key(press(KeyCode::Enter)),
                ChooserAction::Blocked("zadanie jest w kolejce".to_string())
            );
        }

        #[test]
        fn esc_collapses_and_leaves_the_draft() {
            let mut chooser = review_chooser().selecting(1);
            chooser.on_key(press(KeyCode::Enter));
            type_text(&mut chooser, "szkic");
            assert_eq!(chooser.on_key(press(KeyCode::Esc)), ChooserAction::Cancel);
            assert_eq!(chooser.fields_of(1)[0].value(), "szkic");
        }

        #[test]
        fn a_proposed_value_is_marked_until_it_is_edited() {
            let mut chooser = Chooser::new(vec![ChooserItem::new("restart", "Od nowa.")
                .with_field(ChooserField::text("note").proposed("sprawdź testy"))]);
            assert!(chooser.fields_of(0)[0].is_proposed());
            chooser.on_key(press(KeyCode::Tab));
            chooser.on_key(press(KeyCode::Backspace));
            assert!(!chooser.fields_of(0)[0].is_proposed());
            assert_eq!(chooser.fields_of(0)[0].value(), "sprawdź test");
        }

        #[test]
        fn select_and_integer_fields_follow_the_form_rules() {
            let mut chooser = Chooser::new(vec![ChooserItem::new("nowe", "Tworzy zadanie.")
                .with_field(ChooserField::select(
                    "repo",
                    vec!["narsor".to_string(), "other".to_string()],
                ))
                .with_field(ChooserField::integer("count").required())]);
            chooser.on_key(press(KeyCode::Tab));
            chooser.on_key(press(KeyCode::Right));
            assert_eq!(chooser.fields_of(0)[0].value(), "other");
            chooser.on_key(press(KeyCode::Right));
            assert_eq!(
                chooser.fields_of(0)[0].value(),
                "narsor",
                "wraps like the form's select"
            );
            chooser.on_key(press(KeyCode::Down));
            type_text(&mut chooser, "1a2-");
            assert_eq!(
                chooser.fields_of(0)[1].value(),
                "12-",
                "letters are not numbers"
            );
            assert_eq!(chooser.on_key(press(KeyCode::Enter)), ChooserAction::None);
            assert!(
                chooser.fields_of(0)[1].error().is_some(),
                "12- is not an integer"
            );
        }
    }

    mod connection_state {
        use narsor::tui::connection::{Connection, LinkState};
        use narsor::tui::style::Role;
        use std::time::{Duration, Instant};

        #[test]
        fn live_to_retrying_to_down_to_live() {
            let start = Instant::now();
            let mut connection = Connection::new("local");
            assert_eq!(connection.state(), LinkState::Connecting);
            assert!(connection
                .status(start)
                .text
                .contains("connecting to local"));

            connection.on_data(start);
            let status = connection.status(start);
            assert_eq!(
                (status.icon, status.text.as_str(), status.role),
                ("●", "live", Role::Live)
            );
            assert_eq!(connection.mutation_gate(start), Ok(()));
            assert_eq!(connection.age_label(start), None);

            let dropped = start + Duration::from_secs(10);
            connection.on_failure(dropped, Some(Duration::from_secs(12)));
            let status = connection.status(dropped);
            assert_eq!(
                (status.icon, status.text.as_str(), status.role),
                ("◌", "retrying (12s)", Role::Attention)
            );
            assert_eq!(
                connection
                    .status(dropped + Duration::from_millis(2500))
                    .text,
                "retrying (10s)",
                "the countdown is real and rounds up"
            );
            let blocked = connection
                .mutation_gate(dropped + Duration::from_secs(30))
                .expect_err("not live: mutations are refused");
            assert!(blocked.reason.contains("retrying"), "{}", blocked.reason);
            assert!(
                blocked.reason.contains("data from 40s ago"),
                "{}",
                blocked.reason
            );

            let given_up = dropped + Duration::from_secs(40);
            connection.on_failure(given_up, None);
            let status = connection.status(given_up);
            assert_eq!(
                (status.icon, status.text.as_str(), status.role),
                ("✖", "no connection", Role::Problem)
            );
            assert_eq!(
                connection.age_label(given_up),
                Some("data from 50s ago".to_string())
            );
            assert!(connection.is_stale());
            assert!(connection.mutation_gate(given_up).is_err());

            let back = given_up + Duration::from_secs(5);
            connection.on_data(back);
            assert!(connection.is_live() && !connection.is_stale());
            assert_eq!(connection.status(back).text, "live");
            assert_eq!(connection.mutation_gate(back), Ok(()));
            assert_eq!(connection.age_label(back), None);
        }

        #[test]
        fn ages_use_the_largest_short_unit() {
            let start = Instant::now();
            let mut connection = Connection::new("local");
            connection.on_data(start);
            connection.on_failure(start, None);
            for (seconds, expected) in [
                (5, "data from 5s ago"),
                (180, "data from 3m ago"),
                (7300, "data from 2h ago"),
            ] {
                assert_eq!(
                    connection.age_label(start + Duration::from_secs(seconds)),
                    Some(expected.to_string())
                );
            }
        }

        #[test]
        fn without_any_data_there_is_nothing_to_grey_or_age() {
            let now = Instant::now();
            let mut connection = Connection::new("remote");
            connection.on_failure(now, None);
            assert!(!connection.is_stale());
            assert_eq!(connection.age_label(now), None);
            assert!(connection.mutation_gate(now).is_err());
        }
    }

    mod style_roles {
        use narsor::tui::style::{no_color_requested, Role, Styles};
        use narsor::tui::transcript::TranscriptPresentation;
        use ratatui::style::{Color, Modifier, Style};

        const KINDS: [TranscriptPresentation; 7] = [
            TranscriptPresentation::Neutral,
            TranscriptPresentation::Operator,
            TranscriptPresentation::Agent,
            TranscriptPresentation::Conductor,
            TranscriptPresentation::System,
            TranscriptPresentation::Technical,
            TranscriptPresentation::Error,
        ];

        fn all_styles(styles: &Styles) -> Vec<Style> {
            let mut all: Vec<Style> = Role::ALL.iter().map(|role| styles.of(*role)).collect();
            for kind in KINDS {
                all.push(styles.chat_header(kind));
                all.push(styles.chat_body(kind));
            }
            all.push(styles.key_cap());
            all.push(styles.selection_marks(true).style);
            all.push(styles.selection_marks(false).style);
            all
        }

        #[test]
        fn no_color_is_set_and_not_empty() {
            assert!(!no_color_requested(None));
            assert!(!no_color_requested(Some("".into())));
            assert!(no_color_requested(Some("1".into())));
        }

        #[test]
        fn colour_mode_uses_only_the_sixteen_ansi_colours() {
            for style in all_styles(&Styles::new(false)) {
                for colour in [style.fg, style.bg].into_iter().flatten() {
                    // The conductor's brown has no ANSI equivalent.
                    if colour == Color::Indexed(130) {
                        continue;
                    }
                    assert!(
                        !matches!(colour, Color::Rgb(..) | Color::Indexed(_) | Color::Reset),
                        "{colour:?} is not one of the 16 ANSI colours"
                    );
                }
            }
        }

        #[test]
        fn no_color_mode_leaves_only_bold_dim_underline_and_reverse() {
            let allowed =
                Modifier::BOLD | Modifier::DIM | Modifier::UNDERLINED | Modifier::REVERSED;
            for style in all_styles(&Styles::new(true)) {
                assert_eq!((style.fg, style.bg), (None, None), "{style:?}");
                assert!(allowed.contains(style.add_modifier), "{style:?}");
            }
        }

        #[test]
        fn no_role_is_reverse_video_in_either_mode() {
            for no_color in [false, true] {
                let styles = Styles::new(no_color);
                for role in Role::ALL {
                    assert!(
                        !styles.of(role).add_modifier.contains(Modifier::REVERSED),
                        "{role:?} with no_color={no_color}"
                    );
                }
            }
        }

        #[test]
        fn selection_marks_are_thin_in_the_focus_or_the_background_role() {
            let colour = Styles::new(false);
            let focused = colour.selection_marks(true);
            assert_eq!((focused.rule, focused.bar), ("─", "│"));
            assert_eq!(focused.style, colour.of(Role::Focus));
            assert_eq!(focused.style.fg, Some(Color::Cyan));
            let unfocused = colour.selection_marks(false);
            assert_eq!((unfocused.rule, unfocused.bar), ("─", "│"));
            assert_eq!(unfocused.style, colour.of(Role::Done));

            let plain = Styles::new(true);
            let focused = plain.selection_marks(true);
            assert_eq!((focused.rule, focused.bar), ("─", "│"));
            assert!(focused.style.add_modifier.contains(Modifier::BOLD));
            let unfocused = plain.selection_marks(false);
            assert_eq!((unfocused.rule, unfocused.bar), ("─", "│"));
            assert!(unfocused.style.add_modifier.contains(Modifier::DIM));
            for marks in [focused, unfocused] {
                assert!(!marks.style.add_modifier.contains(Modifier::REVERSED));
            }
        }

        #[test]
        fn a_workflow_choice_is_a_background_of_its_own_or_reversed() {
            let colour = Styles::new(false);
            let choice = colour.workflow_choice_background();
            assert!(choice.bg.is_some());
            assert_eq!(choice.fg, None);
            assert!(!choice.add_modifier.contains(Modifier::REVERSED));
            for other in [
                colour.selection_fill(),
                colour.answer_panel_background(),
                colour.field_editing(),
            ] {
                assert_ne!(choice.bg, other.bg, "{other:?}");
            }

            let plain = Styles::new(true).workflow_choice_background();
            assert_eq!((plain.fg, plain.bg), (None, None));
            assert!(plain.add_modifier.contains(Modifier::REVERSED));
        }

        #[test]
        fn roles_follow_the_origin_table() {
            let styles = Styles::new(false);
            assert_eq!(styles.of(Role::Attention).fg, Some(Color::Yellow));
            assert!(styles
                .of(Role::Attention)
                .add_modifier
                .contains(Modifier::BOLD));
            assert_eq!(styles.of(Role::Problem).fg, Some(Color::Red));
            assert_eq!(styles.of(Role::Live).fg, Some(Color::Green));
            assert_eq!(styles.of(Role::Calm), Style::default());
            assert_eq!(styles.of(Role::Done).fg, Some(Color::DarkGray));
            assert_eq!(styles.of(Role::Focus).fg, Some(Color::Cyan));
            assert_eq!(styles.of(Role::Conductor).fg, Some(Color::Indexed(130)));
            assert_eq!(styles.of(Role::Link).fg, Some(Color::Blue));
            assert!(styles
                .of(Role::Link)
                .add_modifier
                .contains(Modifier::UNDERLINED));
        }

        #[test]
        fn the_conversation_kinds_stay_distinguishable_in_colour() {
            let styles = Styles::new(false);
            let headers: Vec<Style> = [
                TranscriptPresentation::Operator,
                TranscriptPresentation::Agent,
                TranscriptPresentation::Conductor,
                TranscriptPresentation::Error,
            ]
            .into_iter()
            .map(|kind| styles.chat_header(kind))
            .collect();
            for (index, header) in headers.iter().enumerate() {
                assert!(headers[index + 1..]
                    .iter()
                    .all(|other| other.fg != header.fg));
            }
        }
    }
}

/// U8: the task application's list — stable order, stream patching, header
/// counters, the finished-tasks filter, moving queued tasks and the
/// connection. Most of it needs no server (a listing and events are handed
/// in).
mod task_app_list {
    use std::time::Instant;

    use crossterm::event::KeyCode;

    use narsor::api::{ApiClient, ClientError};
    use narsor::tui::connection::LinkState;
    use narsor::tui::task_app::list::StateIcon;
    use narsor::tui::task_app::notify::Severity;
    use narsor::tui::task_app::{layout, DetailTab, EventFeed, Focus, Request, TaskApp};

    use narsor_engine::domain::ExecutionStatus;
    use narsor_engine::orchestration::{
        AttentionKind, Observation, QueueReason, RunnerState, TaskEventKind,
    };
    use narsor_protocol::controller::MoveTaskTarget;

    use super::key;

    use super::task_app_support::{
        at, event, ids, listing, queue_view, queued, task, titled, waiting, waiting_for_capacity,
        with_controller, with_runner,
    };

    fn offline_client() -> ApiClient {
        ApiClient::new("127.0.0.1:9".parse().unwrap(), "token")
    }

    fn app() -> TaskApp {
        TaskApp::new(offline_client(), "local", None)
    }

    fn press(app: &mut TaskApp, code: KeyCode) -> Request {
        app.on_key(key(code))
    }

    fn ch(app: &mut TaskApp, character: char) -> Request {
        press(app, KeyCode::Char(character))
    }

    fn titles(app: &TaskApp) -> Vec<String> {
        app.list().rows().into_iter().map(|row| row.title).collect()
    }

    #[test]
    fn a_moved_event_at_the_revision_a_read_already_showed_still_reorders_the_neighbours() {
        let mut app = app();
        // A read that landed between the renumbering of the neighbours and
        // the commit: the moved row is at the event's revision already, the
        // others are still in the old order.
        let mut moved = queued("c", 3);
        moved.revision = 2;
        app.load(listing(vec![queued("a", 1), queued("b", 2), moved], "c0"));
        assert_eq!(titles(&app), ["a", "b", "c"]);

        app.on_stream(event(
            "c1",
            "c",
            2,
            RunnerState::Queued,
            TaskEventKind::Moved {
                rank: 1,
                order: ids(&["c", "a", "b"]),
            },
        ));
        assert_eq!(titles(&app), ["c", "a", "b"]);

        // The same event again, or an older one, changes nothing.
        app.on_stream(event(
            "c1",
            "c",
            1,
            RunnerState::Queued,
            TaskEventKind::Moved {
                rank: 3,
                order: ids(&["a", "b", "c"]),
            },
        ));
        assert_eq!(titles(&app), ["c", "a", "b"]);
    }

    fn row(app: &TaskApp, title: &str) -> (StateIcon, String) {
        let row = app
            .list()
            .rows()
            .into_iter()
            .find(|row| row.title == title)
            .unwrap_or_else(|| panic!("no row {title}"));
        (row.icon, row.label)
    }

    fn note(app: &TaskApp) -> String {
        app.notifier()
            .latest()
            .map(|note| note.text.clone())
            .unwrap_or_default()
    }

    fn controlled(
        id: &str,
        runner_state: &str,
        rank: u32,
    ) -> narsor_engine::controller_protocol::TaskSummary {
        with_controller(task(id, runner_state, rank))
    }

    /// The read the application does after an event: the task as the control
    /// plane sees it now, `change` applied and its state derived again.
    fn reread(
        app: &mut TaskApp,
        id: &str,
        revision: u64,
        change: impl FnOnce(&mut narsor_engine::controller_protocol::TaskSummary),
    ) {
        let mut tasks = app.list().tasks().to_vec();
        let task = tasks
            .iter_mut()
            .find(|task| task.task_id.as_str() == id)
            .unwrap();
        change(task);
        task.state = super::task_app_support::served_state(task);
        task.revision = revision;
        app.load(listing(tasks, "read"));
    }

    mod order {
        use super::*;

        /// Three tasks go queued → provisioning → running → done one after
        /// the other; the rows never move, icons and labels do.
        #[test]
        fn a_state_stream_never_reorders_the_rows() {
            let mut app = app();
            let queued_all = || {
                listing(
                    vec![
                        controlled("a", "queued", 1),
                        controlled("b", "queued", 2),
                        controlled("c", "queued", 3),
                    ],
                    "c0",
                )
            };
            app.load(queued_all());
            let order = vec!["a", "b", "c"];
            assert_eq!(titles(&app), order);
            assert_eq!(row(&app, "b").1, "");

            let mut sequence = 1;
            for (index, id) in ["a", "b", "c"].into_iter().enumerate() {
                sequence += 1;
                app.on_stream(event(
                    &format!("p{id}"),
                    id,
                    sequence,
                    RunnerState::Provisioning,
                    TaskEventKind::ControllerReported {
                        observation: Observation::StartAccepted,
                        lease_epoch: 1,
                    },
                ));
                assert_eq!(titles(&app), order, "{id} provisioning");
                assert!(app.refresh_wanted(), "the event carries no state to show");
                reread(&mut app, id, sequence, |task| task.holds_slot = true);
                assert_eq!(row(&app, id).0, StateIcon::Starting);

                sequence += 1;
                app.on_stream(event(
                    &format!("r{id}"),
                    id,
                    sequence,
                    RunnerState::Running,
                    TaskEventKind::ControllerReported {
                        observation: Observation::RunnerReady,
                        lease_epoch: 1,
                    },
                ));
                assert_eq!(titles(&app), order, "{id} running");
                reread(&mut app, id, sequence, |task| task.holds_slot = true);
                assert_eq!(row(&app, id).0, StateIcon::Running);

                // The debounced read brings the runner's step.
                let mut tasks = app.list().tasks().to_vec();
                tasks[index] =
                    with_runner(tasks[index].clone(), ExecutionStatus::Running, "implement");
                tasks[index].revision = sequence;
                app.load(listing(tasks, "read"));
                assert_eq!(row(&app, id).1, "implement");

                sequence += 1;
                app.on_stream(event(
                    &format!("d{id}"),
                    id,
                    sequence,
                    RunnerState::Running,
                    TaskEventKind::RunnerReported {
                        incarnation: "pod-1".into(),
                        event_cursor: 9,
                        execution_status: ExecutionStatus::Completed,
                        pending_input_id: None,
                        attention: Vec::new(),
                    },
                ));
                assert_eq!(titles(&app), order, "{id} done");
                reread(&mut app, id, sequence, |task| {
                    task.runner.as_mut().unwrap().execution_status = ExecutionStatus::Completed;
                });
                assert_eq!(row(&app, id), (StateIcon::Done, String::new()));
            }
        }

        #[test]
        fn a_stale_event_does_not_undo_a_newer_read() {
            let mut app = app();
            let mut running = controlled("a", "running", 1);
            running.revision = 7;
            app.load(listing(vec![running], "c7"));
            app.on_stream(event(
                "old",
                "a",
                5,
                RunnerState::Queued,
                TaskEventKind::Created,
            ));
            assert_eq!(row(&app, "a").0, StateIcon::Running);
            assert_eq!(
                app.cursor(),
                Some("c7"),
                "a dropped event does not move the cursor"
            );
            assert!(!app.refresh_wanted());
        }

        #[test]
        fn the_list_is_never_sorted_by_state() {
            let mut app = app();
            app.load(listing(
                vec![
                    controlled("done", "running", 1),
                    controlled("queue", "queued", 2),
                    controlled("fail", "interrupted", 3),
                    controlled("run", "running", 4),
                ],
                "c",
            ));
            assert_eq!(titles(&app), ["done", "queue", "fail", "run"]);
        }

        #[test]
        fn slash_filters_by_ticket_title_and_full_id_without_reordering() {
            let mut app = app();
            let alpha = titled(queued("task-a", 1), "Alpha");
            let mut beta = titled(queued("task-b0123456", 2), "Beta");
            beta.ticket = Some("NAR-42".into());
            let gamma = titled(queued("task-c", 3), "Parser cleanup");
            app.load(listing(
                vec![alpha.clone(), beta.clone(), gamma.clone()],
                "c",
            ));
            app.list_mut().select("task-b0123456");

            ch(&mut app, '/');
            for character in "nar-42".chars() {
                ch(&mut app, character);
            }
            assert_eq!(app.list().visible_ids(), ["task-b0123456"]);
            assert_eq!(app.list().selected_id(), Some("task-b0123456"));
            press(&mut app, KeyCode::Enter);

            ch(&mut app, '/');
            for _ in "nar-42".chars() {
                press(&mut app, KeyCode::Backspace);
            }
            for character in "PARSER".chars() {
                ch(&mut app, character);
            }
            assert_eq!(app.list().visible_ids(), ["task-c"]);
            press(&mut app, KeyCode::Enter);

            ch(&mut app, '/');
            for _ in "PARSER".chars() {
                press(&mut app, KeyCode::Backspace);
            }
            for character in "b012".chars() {
                ch(&mut app, character);
            }
            assert_eq!(app.list().visible_ids(), ["task-b0123456"]);
            press(&mut app, KeyCode::Enter);

            ch(&mut app, '/');
            for character in "x".chars() {
                ch(&mut app, character);
            }
            press(&mut app, KeyCode::Esc);
            assert_eq!(app.list().visible_ids(), ["task-b0123456"]);

            ch(&mut app, '/');
            for _ in "b012".chars() {
                press(&mut app, KeyCode::Backspace);
            }
            press(&mut app, KeyCode::Enter);
            assert_eq!(
                app.list().visible_ids(),
                ["task-a", "task-b0123456", "task-c"]
            );
            assert_eq!(
                app.list()
                    .tasks()
                    .iter()
                    .map(|task| task.task_id.as_str())
                    .collect::<Vec<_>>(),
                ["task-a", "task-b0123456", "task-c"]
            );
        }

        #[test]
        fn activity_timestamp_uses_the_state_specific_source_and_skips_final_states() {
            use narsor::tui::task_app::list::TaskList;
            use narsor_engine::orchestration::TaskState;

            let now = at();
            let mut queued = queued("queued", 1);
            queued.state_since = Some(now - chrono::Duration::hours(2));
            queued.queue = Some(queue_view(QueueReason::Admitted));
            let queue_since = queued.queue.as_ref().unwrap().since;

            let mut waiting = task("waiting", "running", 2);
            waiting.state = TaskState::HumanNeeded;
            let attention_since = now - chrono::Duration::minutes(12);
            waiting
                .attention
                .push(narsor_protocol::controller::AttentionItem {
                    kind: AttentionKind::Approval,
                    state_id: Some("review".into()),
                    since: attention_since,
                    waiting_id: "approval-1".into(),
                });

            let mut provisioning = task("provisioning", "provisioning", 3);
            provisioning.state_since = Some(now - chrono::Duration::seconds(30));
            provisioning.queue = Some(queue_view(QueueReason::Admitted));
            let provisioning_since = provisioning.state_since;

            let mut running = task("running", "running", 4);
            running.state_since = Some(now - chrono::Duration::minutes(5));
            let running_since = running.state_since;

            let mut finished = task("finished", "stopped", 5);
            finished.state = TaskState::Finished;
            finished.state_since = Some(now - chrono::Duration::minutes(9));

            let mut list = TaskList::new();
            list.replace(vec![queued, waiting, provisioning, running, finished]);
            let rows = list.rows();
            assert_eq!(rows[0].since, Some(queue_since));
            assert_eq!(rows[1].since, Some(attention_since));
            assert_eq!(rows[2].since, provisioning_since);
            assert_eq!(rows[3].since, running_since);
            assert_eq!(rows[4].since, None);
        }

        #[test]
        fn an_event_for_an_unknown_task_asks_for_a_debounced_read() {
            let mut app = app();
            app.load(listing(vec![queued("a", 1)], "c"));
            app.on_stream(event(
                "n",
                "new",
                1,
                RunnerState::Queued,
                TaskEventKind::Created,
            ));
            assert!(app.refresh_wanted());
            let due = app.next_refresh_due().expect("a refresh is due");
            assert!(due > Instant::now(), "debounced, not immediate");
        }

        #[test]
        fn queue_changes_and_answers_patch_the_row_without_a_read() {
            let mut app = app();
            let mut waiting_task = waiting(controlled("a", "running", 1), AttentionKind::Question);
            waiting_task.runner = Some(narsor_runner());
            app.load(listing(vec![waiting_task, queued("b", 2)], "c"));
            assert_eq!(row(&app, "a").0, StateIcon::NeedsReply);

            let waiting_id = app.list().tasks()[0].attention[0].waiting_id.clone();
            app.on_stream(event(
                "i",
                "a",
                2,
                RunnerState::Running,
                TaskEventKind::InputQueued {
                    input_id: "in-1".into(),
                    pending_input_id: waiting_id,
                    observer: None,
                },
            ));
            assert!(!row(&app, "a").0.needs_operator());
            assert!(!app.refresh_wanted(), "an answer shows without a read");

            app.on_stream(event(
                "q",
                "b",
                2,
                RunnerState::Queued,
                TaskEventKind::QueueChanged {
                    reason: QueueReason::ControllerOffline,
                },
            ));
            assert_eq!(row(&app, "b").0, StateIcon::Blocked);
            assert!(!app.refresh_wanted());
        }

        fn report(
            id: &str,
            sequence: u64,
            event_cursor: u64,
            status: ExecutionStatus,
            pending_input_id: Option<String>,
            attention: Vec<narsor_protocol::controller::AttentionItem>,
        ) -> Option<Result<narsor_protocol::controller::ControlEventEnvelope, ClientError>>
        {
            event(
                id,
                "a",
                sequence,
                RunnerState::Running,
                TaskEventKind::RunnerReported {
                    incarnation: "pod-1".into(),
                    event_cursor,
                    execution_status: status,
                    pending_input_id,
                    attention,
                },
            )
        }

        fn running_app(with_runner: bool) -> TaskApp {
            let mut app = app();
            let mut task = controlled("a", "running", 1);
            if with_runner {
                task.runner = Some(narsor_runner());
            }
            app.load(listing(vec![task], "c"));
            app
        }

        #[test]
        fn a_report_that_moves_only_the_event_cursor_asks_for_no_read() {
            let mut app = running_app(true);
            let cursor = app.list().tasks()[0].runner.as_ref().unwrap().event_cursor;
            for step in 1..=10 {
                app.on_stream(report(
                    &format!("r{step}"),
                    step + 1,
                    cursor + step,
                    ExecutionStatus::Running,
                    None,
                    Vec::new(),
                ));
                assert!(!app.refresh_wanted(), "report {step} changes no row field");
            }
            let runner = app.list().tasks()[0].runner.as_ref().unwrap();
            assert_eq!(runner.event_cursor, cursor + 10);
        }

        #[test]
        fn a_report_that_changes_state_question_or_attention_asks_for_a_read() {
            let mut app = running_app(true);
            app.on_stream(report(
                "s",
                2,
                50,
                ExecutionStatus::Completed,
                None,
                Vec::new(),
            ));
            assert!(app.refresh_wanted(), "status changed");

            let mut app = running_app(true);
            app.on_stream(report(
                "p",
                2,
                50,
                ExecutionStatus::Running,
                Some("wait-1".into()),
                Vec::new(),
            ));
            assert!(app.refresh_wanted(), "a question appeared");

            let item = waiting(controlled("a", "running", 1), AttentionKind::Question).attention[0]
                .clone();
            let mut app = running_app(true);
            app.on_stream(report(
                "t",
                2,
                50,
                ExecutionStatus::Running,
                None,
                vec![item],
            ));
            assert!(app.refresh_wanted(), "attention changed");
        }

        #[test]
        fn a_report_for_a_row_without_a_runner_asks_for_a_read() {
            let mut app = running_app(false);
            app.on_stream(report(
                "n",
                2,
                50,
                ExecutionStatus::Running,
                None,
                Vec::new(),
            ));
            assert!(app.refresh_wanted());
        }

        fn narsor_runner() -> narsor_engine::controller_protocol::RunnerView {
            super::super::task_app_support::runner(ExecutionStatus::Running, "review")
        }

        #[test]
        fn a_problem_wins_over_a_question_in_the_attention_column() {
            let mut app = app();
            let both = waiting(
                waiting(controlled("a", "running", 1), AttentionKind::Question),
                AttentionKind::FailedStep,
            );
            app.load(listing(vec![both], "c"));
            assert_eq!(row(&app, "a").0, StateIcon::Problem);
            let counters = app.list().counters();
            assert_eq!((counters.questions, counters.problems), (0, 1));
        }
    }

    mod waiting_and_header {
        use super::*;

        #[test]
        fn space_walks_the_waiting_tasks_in_a_circle_and_the_rows_stand_still() {
            let mut app = app();
            app.load(listing(
                vec![
                    controlled("a", "running", 1),
                    waiting(controlled("b", "running", 2), AttentionKind::Question),
                    controlled("c", "running", 3),
                    waiting(controlled("d", "running", 4), AttentionKind::Problem),
                ],
                "c",
            ));
            let order = titles(&app);
            let mut visited = Vec::new();
            for _ in 0..5 {
                ch(&mut app, ' ');
                visited.push(app.list().selected_id().unwrap().to_string());
                assert_eq!(titles(&app), order, "the rows do not move");
            }
            assert_eq!(visited, ["b", "d", "b", "d", "b"]);
        }

        #[test]
        fn space_with_nobody_waiting_says_so() {
            let mut app = app();
            app.load(listing(vec![controlled("a", "running", 1)], "c"));
            ch(&mut app, ' ');
            assert_eq!(app.list().selected_id(), Some("a"));
            assert!(note(&app).contains("waits for"));
        }

        #[test]
        fn the_header_counts_questions_and_problems_and_slots() {
            let mut app = app();
            app.load(listing(
                vec![
                    waiting(controlled("a", "running", 1), AttentionKind::Approval),
                    waiting(
                        controlled("b", "running", 2),
                        AttentionKind::ProvisioningFailed,
                    ),
                    controlled("c", "running", 3),
                    waiting_for_capacity(queued("d", 4), 1, 2, 3),
                ],
                "c",
            ));
            let counters = app.list().counters();
            assert_eq!((counters.questions, counters.problems), (1, 1));
            let slots = app.list().slots().expect("slots");
            assert_eq!((slots.used, slots.limit), (2, Some(3)));
        }

        #[test]
        fn slots_without_a_waiting_task_count_what_holds_compute() {
            let mut app = app();
            app.load(listing(
                vec![
                    controlled("a", "running", 1),
                    controlled("b", "paused", 2),
                    controlled("c", "provisioning", 3),
                ],
                "c",
            ));
            let slots = app.list().slots().expect("slots");
            assert_eq!((slots.used, slots.limit), (2, None));
        }

        #[test]
        fn a_title_comes_from_display_and_falls_back_to_the_id() {
            let mut app = app();
            app.load(listing(
                vec![
                    titled(queued("a", 1), "Zmiana API\u{1b}[31m"),
                    queued("plain", 2),
                ],
                "c",
            ));
            let shown = titles(&app);
            assert_eq!(shown[1], "plain");
            assert!(!shown[0].contains('\u{1b}'), "{:?}", shown[0]);
            assert!(shown[0].starts_with("Zmiana API"));
        }
    }

    mod row_title {
        use super::*;

        fn with_title(
            id: &str,
            title: Option<&str>,
        ) -> narsor_engine::controller_protocol::TaskSummary {
            let mut task = queued(id, 1);
            task.title = title.map(str::to_string);
            task
        }

        fn row_title_after_load(task: narsor_engine::controller_protocol::TaskSummary) -> String {
            let mut app = app();
            app.load(listing(vec![task], "c"));
            titles(&app).remove(0)
        }

        #[test]
        fn the_row_shows_the_task_title() {
            let task = with_title("a", Some("Zmiana API zamówień"));
            assert_eq!(row_title_after_load(task), "Zmiana API zamówień");
        }

        #[test]
        fn without_a_title_the_row_shows_the_task_id_until_a_refresh_brings_one() {
            let mut app = app();
            app.load(listing(vec![with_title("a", None)], "c1"));
            assert_eq!(titles(&app), ["a"]);

            let mut retitled = with_title("a", Some("Tytuł dyrygenta"));
            retitled.revision = 2;
            app.load(listing(vec![retitled], "c2"));
            assert_eq!(titles(&app), ["Tytuł dyrygenta"]);
        }

        #[test]
        fn a_blank_title_shows_the_task_id() {
            let task = with_title("task-a", Some("   "));
            assert_eq!(row_title_after_load(task), "task-a");
        }

        #[test]
        fn a_title_with_a_new_line_is_shown_on_one_line() {
            let task = with_title("a", Some("Linia1\nLinia2"));
            let title = row_title_after_load(task);
            assert!(!title.contains('\n'), "{title:?}");
            assert!(
                title.starts_with("Linia1") && title.ends_with("Linia2"),
                "{title:?}"
            );
        }

        #[test]
        fn the_filter_matches_the_task_title_and_the_id() {
            let mut app = app();
            app.load(listing(
                vec![
                    with_title("task-a", Some("Zmiana API zamówień")),
                    with_title("task-b", None),
                ],
                "c",
            ));

            ch(&mut app, '/');
            for character in "api zam".chars() {
                ch(&mut app, character);
            }
            assert_eq!(app.list().visible_ids(), ["task-a"]);
            for _ in "api zam".chars() {
                press(&mut app, KeyCode::Backspace);
            }
            for character in "task-b".chars() {
                ch(&mut app, character);
            }
            assert_eq!(app.list().visible_ids(), ["task-b"]);
        }
    }

    mod refresh_and_filter {
        use super::*;

        #[test]
        fn a_read_changes_neither_the_selection_nor_the_focus_nor_the_tab_nor_the_draft() {
            let mut app = app();
            app.load(listing(
                vec![queued("a", 1), queued("b", 2), queued("c", 3)],
                "c1",
            ));
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Enter);
            press(&mut app, KeyCode::Char(']'));
            app.detail_mut().set_draft("b", "Uwzględnij migrację");
            assert_eq!(app.list().selected_id(), Some("b"));
            assert_eq!(app.focus(), Focus::Details);
            assert_eq!(app.detail().tab(), DetailTab::Progress);

            let mut moved = vec![
                controlled("a", "running", 1),
                controlled("b", "queued", 2),
                controlled("c", "queued", 3),
            ];
            moved[1].revision = 4;
            app.load(listing(moved, "c2"));

            assert_eq!(app.list().selected_id(), Some("b"));
            assert_eq!(app.focus(), Focus::Details);
            assert_eq!(app.detail().tab(), DetailTab::Progress);
            assert_eq!(app.detail().draft("b"), Some("Uwzględnij migrację"));
            assert_eq!(app.cursor(), Some("c2"));
        }

        #[test]
        fn z_hides_finished_tasks_keeps_the_order_and_a_second_z_brings_them_back() {
            let mut app = app();
            let done = |id: &str, rank| {
                with_runner(
                    controlled(id, "running", rank),
                    ExecutionStatus::Completed,
                    "done",
                )
            };
            app.load(listing(
                vec![
                    queued("a", 1),
                    done("x", 2),
                    queued("b", 3),
                    done("y", 4),
                    queued("c", 5),
                ],
                "c",
            ));
            assert_eq!(titles(&app), ["a", "x", "b", "y", "c"]);
            ch(&mut app, 'z');
            assert_eq!(titles(&app), ["a", "b", "c"]);
            assert_eq!(app.list().hidden_count(), 2);
            assert_eq!(app.list().tasks().len(), 5, "hidden, not removed");
            ch(&mut app, 'z');
            assert_eq!(titles(&app), ["a", "x", "b", "y", "c"]);
        }

        #[test]
        fn hiding_the_selected_finished_task_moves_the_selection_to_the_row_below() {
            let mut app = app();
            let done = with_runner(
                controlled("x", "running", 2),
                ExecutionStatus::Completed,
                "done",
            );
            app.load(listing(vec![queued("a", 1), done, queued("b", 3)], "c"));
            press(&mut app, KeyCode::Down);
            assert_eq!(app.list().selected_id(), Some("x"));
            ch(&mut app, 'z');
            assert_eq!(app.list().selected_id(), Some("b"));
        }

        #[test]
        fn a_selected_task_archived_from_the_cli_hands_the_selection_to_the_row_below() {
            let mut app = app();
            app.load(listing(
                vec![queued("a", 1), queued("b", 2), queued("c", 3)],
                "c0",
            ));
            press(&mut app, KeyCode::Down);
            assert_eq!(app.list().selected_id(), Some("b"));

            app.on_stream(event(
                "arch",
                "b",
                2,
                RunnerState::Archived,
                TaskEventKind::Created,
            ));
            assert_eq!(titles(&app), ["a", "c"]);
            assert_eq!(app.list().selected_id(), Some("c"));
            let text = note(&app);
            assert!(
                text.contains("b") && text.contains("archived") && text.contains("c"),
                "{text}"
            );
        }

        #[test]
        /// AE6 (R11, R12, R14): the vim keys, the old letters of the views,
        /// the harness, the limit and the mouse, and the aliases do nothing
        /// on the list: no request, the same selection, focus, view, mouse.
        fn home_and_end_go_to_the_ends_and_the_removed_keys_leave_the_list_alone() {
            let mut app = app();
            app.load(listing(
                vec![queued("a", 1), queued("b", 2), queued("c", 3)],
                "c0",
            ));
            press(&mut app, KeyCode::Down);
            let before = note(&app);
            let removed = "jknhlgGHRAOCLMP".chars().map(KeyCode::Char);
            for code in removed.chain([KeyCode::Tab]) {
                assert_eq!(press(&mut app, code), Request::None, "{code:?}");
                assert_eq!(app.list().selected_id(), Some("b"), "{code:?}");
                assert_eq!(app.focus(), narsor::tui::task_app::Focus::List, "{code:?}");
                assert_eq!(app.view_kind(), narsor::tui::task_app::ViewKind::Tasks);
                assert!(
                    app.overlay().is_none() && !app.view_menu().is_open(),
                    "{code:?}"
                );
                assert!(app.mouse_captured(), "{code:?}");
                assert!(!app.list().is_filtering(), "{code:?}");
                assert_eq!(note(&app), before, "{code:?} says nothing");
            }
            press(&mut app, KeyCode::End);
            assert_eq!(app.list().selected_id(), Some("c"));
            press(&mut app, KeyCode::Home);
            assert_eq!(app.list().selected_id(), Some("a"));
            press(&mut app, KeyCode::Down);
            assert_eq!(app.list().selected_id(), Some("b"));
            press(&mut app, KeyCode::Up);
            assert_eq!(app.list().selected_id(), Some("a"));
        }

        #[test]
        fn archiving_the_last_row_selects_the_one_above() {
            let mut app = app();
            app.load(listing(vec![queued("a", 1), queued("b", 2)], "c0"));
            press(&mut app, KeyCode::End);
            app.load(listing(vec![queued("a", 1)], "c1"));
            assert_eq!(app.list().selected_id(), Some("a"));
            assert!(note(&app).contains("selected a"), "{}", note(&app));
        }
    }

    mod layouts {
        use ratatui::layout::Rect;

        use super::*;
        use layout::Screen;

        #[test]
        fn a_wide_terminal_splits_into_a_narrow_list_and_the_details() {
            let areas = layout::areas(Rect::new(0, 0, 120, 30), Focus::List);
            assert_eq!(areas.screen, Screen::Split);
            assert_eq!(areas.list.unwrap().width, layout::LIST_WIDTH);
            assert_eq!(areas.detail.unwrap().width, 120 - layout::LIST_WIDTH);
            // No frame around the screen: the header is row 0, the bar the
            // last row, and the panels fill what is between them.
            assert_eq!(areas.header, Rect::new(0, 0, 120, 1));
            assert_eq!(areas.bar, Rect::new(0, 29, 120, 1));
            assert_eq!(areas.list.unwrap(), Rect::new(0, 1, layout::LIST_WIDTH, 28));
        }

        #[test]
        fn under_100_columns_the_list_and_the_details_take_turns_full_screen() {
            let on_list = layout::areas(Rect::new(0, 0, 90, 30), Focus::List);
            assert_eq!(on_list.screen, Screen::Full);
            assert!(on_list.list.is_some() && on_list.detail.is_none());
            let on_details = layout::areas(Rect::new(0, 0, 90, 30), Focus::Details);
            assert!(on_details.list.is_none() && on_details.detail.is_some());
            assert_eq!(
                layout::areas(Rect::new(0, 0, 100, 30), Focus::List).screen,
                Screen::Split
            );
            assert_eq!(
                layout::areas(Rect::new(0, 0, 99, 30), Focus::List).screen,
                Screen::Full
            );
        }

        #[test]
        fn under_60_by_20_there_is_only_a_request_for_room() {
            for (width, height) in [(50, 15), (59, 30), (100, 19)] {
                assert_eq!(
                    layout::areas(Rect::new(0, 0, width, height), Focus::List).screen,
                    Screen::TooSmall,
                    "{width}x{height}"
                );
            }
            assert_eq!(
                layout::areas(Rect::new(0, 0, 60, 20), Focus::List).screen,
                Screen::Full
            );
        }

        #[test]
        fn enter_goes_to_the_details_and_esc_comes_back_with_the_selection() {
            let mut app = app();
            app.load(listing(vec![queued("a", 1), queued("b", 2)], "c"));
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Enter);
            assert_eq!(app.focus(), Focus::Details);
            press(&mut app, KeyCode::Esc);
            assert_eq!(app.focus(), Focus::List);
            assert_eq!(app.list().selected_id(), Some("b"));
        }
    }

    mod following {
        use super::*;

        fn running(id: &str) -> narsor_protocol::controller::TaskSummary {
            with_runner(
                with_controller(task(id, "running", 1)),
                ExecutionStatus::Running,
                "review",
            )
        }

        fn follows(app: &TaskApp, id: &str) -> bool {
            app.detail()
                .view(id)
                .is_some_and(|view| view.progress().follows())
        }

        fn conversation_follows(app: &TaskApp, id: &str) -> bool {
            app.detail()
                .view(id)
                .is_some_and(|view| view.conversation().follows())
        }

        /// Opens the running task `b` and turns both follows off, then goes
        /// back to the list with the details on `tab`.
        fn with_follows_off(app: &mut TaskApp, tab: DetailTab) {
            press(app, KeyCode::Enter);
            app.detail_mut().set_tab(DetailTab::Conversation);
            ch(app, 'f');
            app.detail_mut().set_tab(DetailTab::Progress);
            ch(app, 'f');
            press(app, KeyCode::Esc);
            app.detail_mut().set_tab(tab);
            assert_eq!(app.focus(), Focus::List);
            assert!(!follows(app, "b") && !conversation_follows(app, "b"));
        }

        #[test]
        fn f_on_the_list_turns_on_both_follows_and_stays_on_the_list_and_the_tab() {
            for tab in [
                DetailTab::Conversation,
                DetailTab::Info,
                DetailTab::Progress,
            ] {
                let mut app = app();
                app.load(listing(vec![queued("a", 1), running("b")], "c"));
                press(&mut app, KeyCode::Down);
                with_follows_off(&mut app, tab);
                assert_eq!(ch(&mut app, 'f'), Request::None);
                assert_eq!(app.focus(), Focus::List, "{tab:?}");
                assert_eq!(app.detail().tab(), tab);
                assert!(follows(&app, "b") && conversation_follows(&app, "b"));
                let note = app.notifier().latest().expect("a notification");
                assert_eq!(note.severity, Severity::Success);
                // The list's `f` sets, never toggles.
                ch(&mut app, 'f');
                assert!(follows(&app, "b") && conversation_follows(&app, "b"));
            }
        }

        #[test]
        fn f_on_a_task_never_opened_turns_on_both_follows() {
            let mut app = app();
            app.load(listing(vec![queued("a", 1), running("b")], "c"));
            press(&mut app, KeyCode::Down);
            ch(&mut app, 'f');
            assert!(follows(&app, "b") && conversation_follows(&app, "b"));
            assert_eq!(app.focus(), Focus::List);
        }

        #[test]
        fn f_on_a_task_with_no_running_step_warns_and_opens_nothing() {
            let mut app = app();
            app.load(listing(vec![queued("a", 1), running("b")], "c"));
            app.detail_mut().set_tab(DetailTab::Info);
            assert_eq!(ch(&mut app, 'f'), Request::None);
            assert_eq!(app.focus(), Focus::List);
            assert_eq!(app.detail().tab(), DetailTab::Info);
            let note = app.notifier().latest().expect("a notification");
            assert_eq!(note.severity, Severity::Warning);
            assert!(note.text.contains("no running step"), "{}", note.text);
        }
    }

    /// The view menu under the view name (U2): F1, F2, AE1, AE5.
    mod view_menu {
        use super::*;
        use crossterm::event::{KeyEvent, KeyModifiers};
        use narsor::tui::task_app::view_menu::MenuItem;
        use narsor::tui::task_app::MainView;

        fn running(id: &str, revision: u64) -> narsor_protocol::controller::TaskSummary {
            let mut task = with_runner(
                with_controller(task(id, "running", 1)),
                ExecutionStatus::Running,
                "review",
            );
            task.revision = revision;
            task
        }

        fn follows(app: &TaskApp, id: &str) -> bool {
            app.detail()
                .view(id)
                .is_some_and(|view| view.progress().follows())
        }

        /// AE1: the view stays live under the menu, and `Esc` gives it back
        /// as it was.
        #[test]
        fn a_refresh_under_the_open_menu_keeps_it_open_and_esc_changes_nothing() {
            let mut app = app();
            app.load(listing(vec![queued("a", 1), running("b", 1)], "c"));
            press(&mut app, KeyCode::Down);
            ch(&mut app, 'f');
            assert!(follows(&app, "b"));

            press(&mut app, KeyCode::Esc);
            assert_eq!(
                app.view_menu().selected(),
                Some(MenuItem::View(MainView::Tasks))
            );
            app.load(listing(vec![queued("a", 1), running("b", 2)], "d"));
            assert!(app.view_menu().is_open(), "a refresh does not close it");
            assert_eq!(app.list().selected().map(|task| task.revision), Some(2));

            press(&mut app, KeyCode::Esc);
            assert!(!app.view_menu().is_open());
            assert_eq!(app.list().selected_id(), Some("b"));
            assert_eq!(app.focus(), Focus::List);
            assert!(follows(&app, "b"));
        }

        /// AE5, F2: `q` opens the menu on Quit and a second `q` quits;
        /// `Esc` stays; `q` on another item only goes back to Quit.
        #[test]
        fn q_opens_the_menu_on_wyjscie_and_a_second_q_quits() {
            let loaded = || {
                let mut app = app();
                app.load(listing(vec![queued("a", 1)], "c"));
                app
            };
            let mut app = loaded();
            ch(&mut app, 'q');
            assert_eq!(app.view_menu().selected(), Some(MenuItem::Quit));
            ch(&mut app, 'q');
            assert!(app.should_quit());

            let mut app = loaded();
            ch(&mut app, 'q');
            press(&mut app, KeyCode::Esc);
            assert!(!app.view_menu().is_open());
            assert!(!app.should_quit());

            let mut app = loaded();
            ch(&mut app, 'q');
            press(&mut app, KeyCode::Up);
            assert_eq!(app.view_menu().selected(), Some(MenuItem::Help));
            ch(&mut app, 'q');
            assert!(!app.should_quit(), "q elsewhere only goes to Quit");
            assert_eq!(app.view_menu().selected(), Some(MenuItem::Quit));
            press(&mut app, KeyCode::Down);
            assert_eq!(
                app.view_menu().selected(),
                Some(MenuItem::Quit),
                "stops at the end"
            );
            press(&mut app, KeyCode::Enter);
            assert!(app.should_quit());
        }

        /// R7: the current view only closes the menu, no read; another view
        /// is a switch, by `Enter` or `Alt+digit`.
        #[test]
        fn enter_on_the_current_view_only_closes_and_another_view_switches() {
            let mut app = app();
            app.load(listing(vec![queued("a", 1)], "c"));
            press(&mut app, KeyCode::Esc);
            press(&mut app, KeyCode::Up);
            assert_eq!(
                app.view_menu().selected(),
                Some(MenuItem::View(MainView::Tasks)),
                "stops at the top"
            );
            assert_eq!(press(&mut app, KeyCode::Enter), Request::None);
            assert!(!app.view_menu().is_open());

            press(&mut app, KeyCode::Esc);
            press(&mut app, KeyCode::Down);
            assert_eq!(
                press(&mut app, KeyCode::Enter),
                Request::SwitchView(MainView::History)
            );

            let alt = |digit| KeyEvent::new(KeyCode::Char(digit), KeyModifiers::ALT);
            assert_eq!(
                app.on_key(alt('4')),
                Request::SwitchView(MainView::Repositories)
            );
            assert_eq!(app.on_key(alt('1')), Request::None, "Tasks is shown");
            press(&mut app, KeyCode::Esc);
            assert_eq!(app.on_key(alt('3')), Request::SwitchView(MainView::Queues));
            assert!(!app.view_menu().is_open());
        }
    }

    mod moving {
        use super::*;

        fn ctrl_key(app: &mut TaskApp, code: KeyCode) -> Request {
            app.on_key(crossterm::event::KeyEvent::new(
                code,
                crossterm::event::KeyModifiers::CONTROL,
            ))
        }

        fn expect_move(request: Request) -> narsor::tui::task_app::list::MoveRequest {
            match request {
                Request::Move(request) => request,
                other => panic!("a move was expected, got {other:?}"),
            }
        }

        #[test]
        fn plus_and_minus_ask_to_go_before_the_row_above_and_after_the_row_below() {
            let mut app = app();
            app.load(listing(
                vec![queued("a", 1), queued("b", 2), queued("c", 3)],
                "c",
            ));
            press(&mut app, KeyCode::Down);
            let up = expect_move(ch(&mut app, '+'));
            assert_eq!(up.target, MoveTaskTarget::Before("a".into()));
            let down = expect_move(ch(&mut app, '-'));
            assert_eq!(down.target, MoveTaskTarget::After("c".into()));
            assert_eq!(down.generation, 1);
        }

        #[test]
        fn plus_and_minus_move_from_the_details_too_and_the_ctrl_arrows_do_nothing() {
            let mut app = app();
            app.load(listing(
                vec![queued("a", 1), queued("b", 2), queued("c", 3)],
                "c",
            ));
            press(&mut app, KeyCode::Down);
            for code in [KeyCode::Up, KeyCode::Down] {
                assert_eq!(
                    ctrl_key(&mut app, code),
                    Request::None,
                    "list: Ctrl+{code:?}"
                );
            }
            press(&mut app, KeyCode::Enter);
            assert_eq!(app.focus(), Focus::Details);
            for code in [KeyCode::Up, KeyCode::Down] {
                assert_eq!(
                    ctrl_key(&mut app, code),
                    Request::None,
                    "details: Ctrl+{code:?}"
                );
            }
            let up = expect_move(ch(&mut app, '+'));
            assert_eq!(up.target, MoveTaskTarget::Before("a".into()));
            let down = expect_move(ch(&mut app, '-'));
            assert_eq!(down.target, MoveTaskTarget::After("c".into()));
        }

        #[test]
        fn plus_on_the_first_row_and_minus_on_the_last_say_there_is_nowhere_to_go() {
            let mut app = app();
            app.load(listing(vec![queued("a", 1), queued("b", 2)], "c"));
            assert_eq!(ch(&mut app, '+'), Request::None);
            assert!(note(&app).contains("first"), "{}", note(&app));
            press(&mut app, KeyCode::End);
            assert_eq!(ch(&mut app, '-'), Request::None);
            assert!(note(&app).contains("last"), "{}", note(&app));
        }

        #[test]
        fn minus_on_a_running_task_says_so_and_sends_nothing() {
            let mut app = app();
            app.load(listing(
                vec![queued("a", 1), controlled("b", "running", 2)],
                "c",
            ));
            press(&mut app, KeyCode::Down);
            assert_eq!(ch(&mut app, '-'), Request::None);
            assert_eq!(note(&app), "move: the task is not queued");
            assert_eq!(app.notifier().latest().unwrap().severity, Severity::Warning);
        }

        #[test]
        fn a_move_is_refused_with_a_reason_while_the_connection_is_down() {
            let mut app = app();
            // Never heard from the server: connecting.
            app.on_stream(Some(Err(ClientError::Unavailable("refused".into()))));
            assert_eq!(app.connection().state(), LinkState::Connecting);
            assert!(!app.mutation_allowed());
            assert!(note(&app).contains("connecting"), "{}", note(&app));
        }
    }

    mod connection {
        use super::*;

        fn status(app: &TaskApp) -> String {
            let status = app.connection().status(Instant::now());
            format!("{} {}", status.icon, status.text)
        }

        #[test]
        fn the_stream_dropping_and_coming_back_changes_the_header_not_the_rows() {
            let mut app = app();
            app.load(listing(vec![queued("a", 1), queued("b", 2)], "c"));
            assert_eq!(status(&app), "● live");

            app.on_stream(Some(Err(ClientError::Unavailable("reset".into()))));
            assert!(status(&app).starts_with("◌ retrying ("), "{}", status(&app));
            assert!(app.connection().is_stale());
            assert_eq!(titles(&app), ["a", "b"], "the data stays, grey");
            assert!(!app.mutation_allowed());
            assert!(note(&app).contains("retrying"), "{}", note(&app));

            app.on_stream(event(
                "e",
                "a",
                2,
                RunnerState::Provisioning,
                TaskEventKind::Created,
            ));
            assert_eq!(status(&app), "● live");
            assert!(app.mutation_allowed());
        }

        #[test]
        fn a_stream_that_ends_for_good_is_no_connection_and_is_not_reopened() {
            let mut app = app();
            app.load(listing(vec![queued("a", 1)], "c"));
            app.on_stream(Some(Err(ClientError::Unauthorized)));
            assert_eq!(status(&app), "✖ no connection");
            assert!(app.stream_ended());
            let mut feed = EventFeed::new(offline_client());
            feed.ensure_open(&app);
            assert!(!feed.is_open());
        }

        #[test]
        fn a_read_that_worked_follows_an_ended_stream_again() {
            let mut app = app();
            app.load(listing(vec![queued("a", 1)], "c"));
            app.on_stream(Some(Err(ClientError::Unauthorized)));
            let mut feed = EventFeed::new(offline_client());
            feed.ensure_open(&app);
            assert!(!feed.is_open());

            app.load(listing(vec![queued("a", 1)], "c2"));
            assert!(!app.stream_ended());
            feed.ensure_open(&app);
            assert!(feed.is_open(), "the feed resumes from the new cursor");

            // And ending again closes what is left of it.
            app.on_stream(None);
            feed.ensure_open(&app);
            assert!(!feed.is_open());
        }
    }
}

mod task_app_detail {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    use narsor::api::{ApiClient, ClientError};
    use narsor::tui::style::Styles;
    use narsor::tui::task_app::detail::{
        self, closed_run_message, hyperlinks_supported, queue_text, readiness, short_age,
        unstarted_message, DetailRead, Readiness,
    };
    use narsor::tui::task_app::tabs::conversation::{
        AttemptRead, Attempts, Conversation, ReadFailure,
    };
    use narsor::tui::task_app::tabs::events::Availability;
    use narsor::tui::task_app::tabs::info;
    use narsor::tui::task_app::tabs::progress::Progress;
    use narsor::tui::task_app::{DetailTab, Focus, TaskApp};
    use narsor::tui::transcript::{TranscriptEntry, TranscriptEntryId};
    use narsor_engine::controller_protocol::{
        ConversationUnavailableReason, ExecutionEventsResponse, ExecutionEventsSource,
    };
    use narsor_engine::domain::{Event, ExecutionStatus};
    use narsor_engine::engine::{ConversationState, PositionStatus};
    use narsor_engine::orchestration::{QueueReason, RunnerState, TaskEventKind};

    use super::task_app_support::{
        event, execution_events, listing, position, queued, task, timeline, titled,
        with_controller, with_runner,
    };

    fn offline_client() -> ApiClient {
        ApiClient::new("127.0.0.1:9".parse().unwrap(), "token")
    }

    fn app() -> TaskApp {
        TaskApp::new(offline_client(), "local", None)
    }

    fn press(app: &mut TaskApp, code: KeyCode) {
        app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
    }

    fn ch(app: &mut TaskApp, character: char) {
        press(app, KeyCode::Char(character));
    }

    fn running(id: &str, rank: u32) -> narsor_engine::controller_protocol::TaskSummary {
        with_runner(
            with_controller(task(id, "running", rank)),
            ExecutionStatus::Running,
            "review",
        )
    }

    /// An app over running `a` and `b`, with the details of `a` open on the
    /// tab they open on: *Conversation*.
    fn details_app() -> TaskApp {
        let mut app = app();
        app.load(listing(
            vec![
                titled(running("a", 1), "NAR-1"),
                titled(running("b", 2), "NAR-2"),
            ],
            "c",
        ));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.focus(), Focus::Details);
        assert_eq!(app.detail().tab(), DetailTab::Conversation);
        app
    }

    /// [`details_app`] on *Progress*, the timeline.
    fn progress_app() -> TaskApp {
        let mut app = details_app();
        press(&mut app, KeyCode::Char(']'));
        assert_eq!(app.detail().tab(), DetailTab::Progress);
        app
    }

    fn read_timeline(app: &mut TaskApp, id: &str, revision: u64, steps: &[&str], current: &str) {
        let positions = steps
            .iter()
            .map(|state| {
                let status = if format!("{state} #1") == current {
                    PositionStatus::InProgress
                } else {
                    PositionStatus::Succeeded
                };
                position(state, status)
            })
            .collect();
        app.on_detail_read(
            id,
            revision,
            DetailRead::Timeline(Ok(timeline(id, positions, Some(current)))),
        );
    }

    fn selected_step(app: &TaskApp, id: &str) -> Option<String> {
        app.detail()
            .view(id)
            .and_then(|view| view.progress().selected_label().map(str::to_string))
    }

    mod progress {
        use super::*;

        #[test]
        fn follows_a_new_step_after_an_event() {
            let mut app = progress_app();
            read_timeline(&mut app, "a", 1, &["plan", "edit", "review"], "review #1");
            assert_eq!(selected_step(&app, "a").as_deref(), Some("review #1"));
            assert_eq!(
                app.detail().view("a").unwrap().progress().step_count(),
                Some((3, 3))
            );

            // The runner moves on: the event bumps the row's revision, which makes the
            // details due, and the new timeline takes the selection with it.
            app.on_stream(event(
                "e",
                "a",
                2,
                RunnerState::Running,
                TaskEventKind::Created,
            ));
            assert!(app.detail().view("a").unwrap().progress().needs_read(2));
            read_timeline(
                &mut app,
                "a",
                2,
                &["plan", "edit", "review", "test"],
                "test #1",
            );
            assert_eq!(selected_step(&app, "a").as_deref(), Some("test #1"));
            assert_eq!(
                app.detail().view("a").unwrap().progress().step_count(),
                Some((4, 4))
            );
        }

        #[test]
        fn f_stops_following_and_the_cursor_stays_on_its_step() {
            let mut app = progress_app();
            read_timeline(&mut app, "a", 1, &["plan", "edit", "review"], "review #1");
            assert!(app.detail().view("a").unwrap().progress().follows());

            ch(&mut app, 'f');
            assert!(!app.detail().view("a").unwrap().progress().follows());
            read_timeline(
                &mut app,
                "a",
                2,
                &["plan", "edit", "review", "test"],
                "test #1",
            );
            assert_eq!(
                selected_step(&app, "a").as_deref(),
                Some("review #1"),
                "the cursor stays where it is"
            );

            ch(&mut app, 'f');
            assert_eq!(
                selected_step(&app, "a").as_deref(),
                Some("test #1"),
                "following again picks the running step up"
            );
        }

        #[test]
        fn moving_by_hand_ends_the_following_and_a_refresh_changes_neither() {
            let mut app = progress_app();
            read_timeline(&mut app, "a", 1, &["plan", "edit", "review"], "review #1");
            press(&mut app, KeyCode::Up);
            assert_eq!(selected_step(&app, "a").as_deref(), Some("edit #1"));
            assert!(!app.detail().view("a").unwrap().progress().follows());

            let tasks = vec![
                titled(running("a", 1), "NAR-1"),
                titled(running("b", 2), "NAR-2"),
            ];
            app.load(listing(tasks, "d"));
            read_timeline(&mut app, "a", 1, &["plan", "edit", "review"], "review #1");
            assert_eq!(selected_step(&app, "a").as_deref(), Some("edit #1"));
            assert!(!app.detail().view("a").unwrap().progress().follows());
            assert_eq!(app.detail().tab(), DetailTab::Progress);
            assert_eq!(app.focus(), Focus::Details);

            press(&mut app, KeyCode::Home);
            assert_eq!(selected_step(&app, "a").as_deref(), Some("plan #1"));
            press(&mut app, KeyCode::End);
            assert_eq!(selected_step(&app, "a").as_deref(), Some("review #1"));
        }

        #[test]
        fn coming_back_to_a_task_finds_its_tab_and_cursor() {
            let mut app = progress_app();
            read_timeline(&mut app, "a", 1, &["plan", "edit", "review"], "review #1");
            press(&mut app, KeyCode::Up);
            press(&mut app, KeyCode::Up);
            assert_eq!(selected_step(&app, "a").as_deref(), Some("plan #1"));
            press(&mut app, KeyCode::Char(']'));
            assert_eq!(app.detail().tab(), DetailTab::Events);
            app.on_detail_read(
                "a",
                1,
                DetailRead::Events {
                    after: 0,
                    result: Ok(ExecutionEventsResponse::Available {
                        events: execution_events(5),
                        has_more: false,
                        source: ExecutionEventsSource::Runner,
                    }),
                },
            );
            press(&mut app, KeyCode::Up);
            press(&mut app, KeyCode::Up);
            assert_eq!(app.detail().view("a").unwrap().events().cursor(), 2);

            // Away to b and back.
            press(&mut app, KeyCode::Esc);
            press(&mut app, KeyCode::Down);
            assert_eq!(app.list().selected_id(), Some("b"));
            press(&mut app, KeyCode::Enter);
            assert_eq!(
                app.detail().tab(),
                DetailTab::Events,
                "the tab is the operator's, not the task's"
            );
            assert!(app
                .detail()
                .view("b")
                .is_none_or(|view| view.events().events().is_empty()));
            press(&mut app, KeyCode::Esc);
            press(&mut app, KeyCode::Up);
            press(&mut app, KeyCode::Enter);

            assert_eq!(app.list().selected_id(), Some("a"));
            assert_eq!(app.detail().view("a").unwrap().events().cursor(), 2);
            assert_eq!(selected_step(&app, "a").as_deref(), Some("plan #1"));
            assert!(!app.detail().view("a").unwrap().progress().follows());
        }

        #[test]
        fn a_failed_timeline_read_is_a_message_in_the_tab_and_the_rest_works() {
            let mut app = progress_app();
            app.on_detail_read(
                "a",
                1,
                DetailRead::Timeline(Err(ClientError::Degraded {
                    code: "runner_timeout".into(),
                    message: "the runner did not answer".into(),
                    retry_after: None,
                })),
            );
            let view = app.detail().view("a").unwrap();
            assert_eq!(view.progress().failure(), Some("the runner did not answer"));
            assert!(
                app.connection().is_live(),
                "a 503 with a reason is not a lost connection"
            );

            // The other tabs still work.
            press(&mut app, KeyCode::Char(']'));
            press(&mut app, KeyCode::Char(']'));
            press(&mut app, KeyCode::Char(']'));
            press(&mut app, KeyCode::Char(']'));
            assert_eq!(app.detail().tab(), DetailTab::Info);
            let lines = info::lines(app.list().selected().unwrap(), &Styles::new(false), false);
            assert!(!lines.is_empty());

            // The next good read clears the message.
            read_timeline(&mut app, "a", 1, &["plan"], "plan #1");
            assert_eq!(app.detail().view("a").unwrap().progress().failure(), None);
        }
    }

    /// *Progress* has two levels of focus: the timeline and the selected
    /// step's conversation (R1–R5).
    mod step_conversation {
        use super::*;
        use narsor::tui::keymap::Context;
        use narsor::tui::task_app::StepFocus;
        use narsor_engine::engine::Position;

        fn recorded(state: &str, status: PositionStatus) -> Position {
            let mut step = position(state, status);
            step.conversation = ConversationState::Recorded;
            step
        }

        /// A timeline of `a` whose every step has a recorded conversation.
        fn read_recorded(app: &mut TaskApp, revision: u64, steps: &[&str], current: &str) {
            let positions = steps
                .iter()
                .map(|state| {
                    let status = if format!("{state} #1") == current {
                        PositionStatus::InProgress
                    } else {
                        PositionStatus::Succeeded
                    };
                    recorded(state, status)
                })
                .collect();
            read_positions(app, revision, positions, current);
        }

        fn read_positions(
            app: &mut TaskApp,
            revision: u64,
            positions: Vec<Position>,
            current: &str,
        ) {
            app.on_detail_read(
                "a",
                revision,
                DetailRead::Timeline(Ok(timeline("a", positions, Some(current)))),
            );
        }

        fn entry(id: &str) -> TranscriptEntry {
            TranscriptEntry::new(
                TranscriptEntryId::from(id),
                vec![format!("line {id}")],
                id.as_bytes().to_vec(),
            )
            .with_header(format!("AGENT · {id}"))
        }

        fn attempt_read(entries: &[&str], next_entry: u64, no_record: bool) -> AttemptRead {
            AttemptRead {
                entries: entries.iter().map(|id| entry(id)).collect(),
                next_entry,
                closed: false,
                truncated_tail: false,
                complete: true,
                no_record,
                source: narsor_engine::controller_protocol::ExecutionEventsSource::Runner,
                recorded_at: None,
            }
        }

        /// The conversation of `state`'s attempt, read `from` an entry.
        fn read_step(app: &mut TaskApp, revision: u64, state: &str, from: u64, read: AttemptRead) {
            app.on_detail_read(
                "a",
                revision,
                DetailRead::Attempt {
                    attempt_id: format!("act-{state}"),
                    from,
                    result: Ok(read),
                },
            );
        }

        /// The details of `a` on *Progress*: `plan` done, `implement` running,
        /// both with three entries read.
        fn on_the_axis() -> TaskApp {
            let mut app = progress_app();
            read_recorded(&mut app, 1, &["plan", "implement"], "implement #1");
            for state in ["plan", "implement"] {
                read_step(
                    &mut app,
                    1,
                    state,
                    0,
                    attempt_read(&["1", "2", "3"], 3, false),
                );
            }
            assert_eq!(app.step_focus(), StepFocus::Axis);
            app
        }

        fn layer(app: &TaskApp) -> Option<Context> {
            app.key_context().layer
        }

        fn draw(app: &mut TaskApp, width: u16, height: u16) {
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| {
                    narsor::tui::task_app::layout::render(
                        frame,
                        app,
                        &Styles::new(false),
                        std::time::Instant::now(),
                    )
                })
                .unwrap();
        }

        fn selected_entry(app: &TaskApp, state: &str) -> Option<String> {
            let view = app.detail().view("a")?;
            assert_eq!(
                view.progress().selected_label(),
                Some(format!("{state} #1").as_str())
            );
            view.step_conversation()?
                .transcript()
                .selected_entry()
                .map(|id| id.as_str().rsplit('/').next().unwrap().to_string())
        }

        fn note(app: &TaskApp) -> Option<String> {
            app.notifier().latest().map(|note| note.text.clone())
        }

        /// AE3: `Esc` goes back one level at a time; only on the list does
        /// it open the view menu, on Tasks.
        #[test]
        fn esc_leaves_the_step_then_the_details_and_on_the_list_opens_the_view_menu() {
            use narsor::tui::task_app::view_menu::MenuItem;
            use narsor::tui::task_app::MainView;

            let mut app = on_the_axis();
            press(&mut app, KeyCode::Enter);
            assert_eq!(app.step_focus(), StepFocus::Conversation);

            press(&mut app, KeyCode::Esc);
            assert_eq!(
                (app.step_focus(), app.focus()),
                (StepFocus::Axis, Focus::Details)
            );
            press(&mut app, KeyCode::Esc);
            assert_eq!(app.focus(), Focus::List);
            assert!(!app.view_menu().is_open());
            press(&mut app, KeyCode::Esc);
            assert_eq!(
                app.view_menu().selected(),
                Some(MenuItem::View(MainView::Tasks))
            );
        }

        #[test]
        fn enter_reads_the_steps_conversation_and_esc_goes_back_to_the_same_step() {
            let mut app = on_the_axis();
            assert_eq!(layer(&app), Some(Context::Axis));

            press(&mut app, KeyCode::Enter);
            assert_eq!(app.step_focus(), StepFocus::Conversation);
            assert_eq!(layer(&app), Some(Context::StepConversation));
            assert_eq!(
                selected_entry(&app, "implement").as_deref(),
                Some("3"),
                "the conversation opens where it was: on the last entry"
            );

            press(&mut app, KeyCode::Home);
            press(&mut app, KeyCode::Down);
            assert_eq!(selected_entry(&app, "implement").as_deref(), Some("2"));
            assert_eq!(
                selected_step(&app, "a").as_deref(),
                Some("implement #1"),
                "j picks an entry, not a step"
            );

            press(&mut app, KeyCode::Esc);
            assert_eq!(app.step_focus(), StepFocus::Axis);
            assert_eq!(app.focus(), Focus::Details);
            assert_eq!(selected_step(&app, "a").as_deref(), Some("implement #1"));
            assert_eq!(
                selected_entry(&app, "implement").as_deref(),
                Some("2"),
                "the place in the conversation is kept for the way back"
            );

            press(&mut app, KeyCode::Esc);
            assert_eq!(app.focus(), Focus::List);
        }

        #[test]
        fn only_enter_and_esc_enter_and_leave_the_step_not_the_side_arrows() {
            let mut app = on_the_axis();
            press(&mut app, KeyCode::Right);
            assert_eq!(app.step_focus(), StepFocus::Axis, "→ is not a second Enter");
            press(&mut app, KeyCode::Enter);
            assert_eq!(app.step_focus(), StepFocus::Conversation);
            press(&mut app, KeyCode::Up);
            assert_eq!(selected_entry(&app, "implement").as_deref(), Some("2"));
            press(&mut app, KeyCode::Left);
            assert_eq!(
                app.step_focus(),
                StepFocus::Conversation,
                "← is not a second Esc"
            );
            press(&mut app, KeyCode::Esc);
            assert_eq!(app.step_focus(), StepFocus::Axis);
            assert_eq!(app.focus(), Focus::Details);
            assert_eq!(selected_step(&app, "a").as_deref(), Some("implement #1"));
        }

        #[test]
        fn a_step_without_a_record_keeps_the_focus_on_the_axis_and_says_nothing() {
            let mut app = progress_app();
            read_timeline(&mut app, "a", 1, &["analyze"], "analyze #1");
            let before = note(&app);
            press(&mut app, KeyCode::Enter);
            assert_eq!(app.step_focus(), StepFocus::Axis);
            assert_eq!(layer(&app), Some(Context::Axis));
            assert_eq!(app.focus(), Focus::Details);
            assert_eq!(note(&app), before, "no notification");
        }

        #[test]
        fn a_step_with_nothing_to_show_cannot_be_entered() {
            // Not read yet.
            let mut app = progress_app();
            read_recorded(&mut app, 1, &["plan"], "plan #1");
            press(&mut app, KeyCode::Enter);
            assert_eq!(app.step_focus(), StepFocus::Axis, "not read yet");

            // Recorded, but without the attempt's id.
            let mut app = progress_app();
            let mut step = recorded("plan", PositionStatus::Succeeded);
            step.action_execution_id = None;
            read_positions(&mut app, 1, vec![step], "plan #1");
            press(&mut app, KeyCode::Enter);
            assert_eq!(app.step_focus(), StepFocus::Axis, "no attempt");

            // Never created.
            let mut app = progress_app();
            let mut step = position("plan", PositionStatus::Failed);
            step.conversation = ConversationState::NotCreated {
                reason: "the harness did not start".into(),
            };
            read_positions(&mut app, 1, vec![step], "plan #1");
            press(&mut app, KeyCode::Enter);
            assert_eq!(app.step_focus(), StepFocus::Axis, "never created");

            // The runner holds no record of it.
            let mut app = progress_app();
            read_recorded(&mut app, 1, &["plan"], "plan #1");
            read_step(&mut app, 1, "plan", 0, attempt_read(&[], 0, true));
            press(&mut app, KeyCode::Enter);
            assert_eq!(app.step_focus(), StepFocus::Axis, "no record");

            // Running, nothing said yet.
            let mut app = progress_app();
            read_recorded(&mut app, 1, &["plan"], "plan #1");
            read_step(&mut app, 1, "plan", 0, attempt_read(&[], 0, false));
            press(&mut app, KeyCode::Enter);
            assert_eq!(app.step_focus(), StepFocus::Axis, "no entry yet");

            // The first entry opens the way.
            read_step(&mut app, 2, "plan", 0, attempt_read(&["1"], 1, false));
            press(&mut app, KeyCode::Enter);
            assert_eq!(app.step_focus(), StepFocus::Conversation);
        }

        #[test]
        fn a_new_step_does_not_move_the_axis_while_its_conversation_is_read() {
            let mut app = progress_app();
            read_recorded(&mut app, 1, &["plan"], "plan #1");
            read_step(&mut app, 1, "plan", 0, attempt_read(&["1"], 1, false));
            assert!(app.detail().view("a").unwrap().progress().follows());
            press(&mut app, KeyCode::Enter);
            assert_eq!(app.step_focus(), StepFocus::Conversation);

            read_recorded(&mut app, 2, &["plan", "implement"], "implement #1");
            assert_eq!(selected_step(&app, "a").as_deref(), Some("plan #1"));
            assert_eq!(app.step_focus(), StepFocus::Conversation);
            assert!(app.detail().view("a").unwrap().progress().follows());

            press(&mut app, KeyCode::Esc);
            assert_eq!(
                selected_step(&app, "a").as_deref(),
                Some("implement #1"),
                "back on the axis, the following catches up"
            );
        }

        #[test]
        fn without_following_the_way_back_keeps_the_step() {
            let mut app = on_the_axis();
            press(&mut app, KeyCode::Up);
            assert!(!app.detail().view("a").unwrap().progress().follows());
            press(&mut app, KeyCode::Enter);
            read_recorded(&mut app, 2, &["plan", "implement", "review"], "review #1");
            press(&mut app, KeyCode::Esc);
            assert_eq!(selected_step(&app, "a").as_deref(), Some("plan #1"));
        }

        #[test]
        fn f_does_nothing_in_the_conversation() {
            let mut app = on_the_axis();
            press(&mut app, KeyCode::Enter);
            press(&mut app, KeyCode::Home);
            ch(&mut app, 'f');
            assert!(app.detail().view("a").unwrap().progress().follows());
            assert_eq!(
                selected_entry(&app, "implement").as_deref(),
                Some("1"),
                "f is not the end of the conversation either"
            );
            assert_eq!(app.step_focus(), StepFocus::Conversation);
        }

        #[test]
        fn a_step_that_leaves_the_run_drops_the_focus_to_the_axis_and_says_so() {
            let mut app = on_the_axis();
            press(&mut app, KeyCode::Up);
            press(&mut app, KeyCode::Enter);
            assert_eq!(app.step_focus(), StepFocus::Conversation);
            read_recorded(&mut app, 2, &["implement"], "implement #1");
            assert_eq!(app.step_focus(), StepFocus::Axis);
            assert_eq!(layer(&app), Some(Context::Axis));
            assert_eq!(selected_step(&app, "a").as_deref(), Some("implement #1"));
            let said = note(&app).unwrap_or_default();
            assert!(said.contains("plan #1"), "{said}");
            assert_eq!(
                app.notifier().latest().unwrap().severity,
                narsor::tui::task_app::notify::Severity::Warning
            );
        }

        #[test]
        fn a_conversation_that_stops_being_shown_drops_the_focus_quietly() {
            let mut app = on_the_axis();
            press(&mut app, KeyCode::Enter);
            let before = note(&app);
            read_step(&mut app, 2, "implement", 0, attempt_read(&[], 0, true));
            assert_eq!(app.step_focus(), StepFocus::Axis);
            assert_eq!(note(&app), before, "no notification");
        }

        #[test]
        fn a_failed_read_keeps_the_conversation_and_what_was_read() {
            let mut app = on_the_axis();
            press(&mut app, KeyCode::Enter);
            app.on_detail_read(
                "a",
                2,
                DetailRead::Attempt {
                    attempt_id: "act-implement".to_string(),
                    from: 3,
                    result: Err(ClientError::Degraded {
                        code: "runner_timeout".into(),
                        message: "the runner did not answer".into(),
                        retry_after: None,
                    }),
                },
            );
            assert_eq!(app.step_focus(), StepFocus::Conversation);
        }

        #[test]
        fn switching_the_tab_leaves_the_conversation_for_the_axis() {
            let mut app = on_the_axis();
            press(&mut app, KeyCode::Enter);
            press(&mut app, KeyCode::Char('['));
            assert_eq!(app.detail().tab(), DetailTab::Conversation);
            assert_eq!(layer(&app), Some(Context::AgentConversation));
            press(&mut app, KeyCode::Char(']'));
            assert_eq!(app.detail().tab(), DetailTab::Progress);
            assert_eq!(app.step_focus(), StepFocus::Axis);
            assert_eq!(layer(&app), Some(Context::Axis));
        }

        #[test]
        fn another_selected_task_starts_on_the_axis() {
            let mut app = on_the_axis();
            press(&mut app, KeyCode::Enter);
            assert_eq!(app.step_focus(), StepFocus::Conversation);
            // `a` was archived elsewhere: the selection moves to `b`.
            app.load(listing(vec![titled(running("b", 2), "NAR-2")], "d"));
            assert_eq!(app.list().selected_id(), Some("b"));
            assert_eq!(app.focus(), Focus::Details);
            assert_eq!(app.step_focus(), StepFocus::Axis);
            assert_eq!(layer(&app), Some(Context::Axis));
        }

        #[test]
        fn opening_the_details_again_starts_on_the_axis() {
            let mut app = on_the_axis();
            press(&mut app, KeyCode::Enter);
            // Help and back: the level stays.
            ch(&mut app, '?');
            assert!(app.is_help_open());
            ch(&mut app, 'x');
            assert_eq!(app.step_focus(), StepFocus::Conversation);
            // Away to b and back to a.
            press(&mut app, KeyCode::Esc);
            press(&mut app, KeyCode::Esc);
            assert_eq!(app.focus(), Focus::List);
            press(&mut app, KeyCode::Enter);
            assert_eq!(app.step_focus(), StepFocus::Axis);
            assert_eq!(
                selected_step(&app, "a").as_deref(),
                Some("implement #1"),
                "and the timeline follows again"
            );
        }

        fn read_events(app: &mut TaskApp, events: Vec<narsor_engine::domain::Event>) {
            use narsor_engine::controller_protocol::{
                ExecutionEventsResponse, ExecutionEventsSource,
            };
            app.on_detail_read(
                "a",
                1,
                DetailRead::Events {
                    after: 0,
                    result: Ok(ExecutionEventsResponse::Available {
                        events,
                        has_more: false,
                        source: ExecutionEventsSource::Runner,
                    }),
                },
            );
        }

        fn choice_ids(app: &TaskApp) -> Vec<String> {
            app.detail()
                .view("a")
                .unwrap()
                .progress()
                .step_view()
                .map(|view| {
                    view.transcript()
                        .entries()
                        .iter()
                        .filter(|entry| entry.workflow_choice)
                        .map(|entry| entry.id.as_str().to_string())
                        .collect()
                })
                .unwrap_or_default()
        }

        /// R1, R13: *Progress* shows the choice made in the step, and the
        /// step still running has none until an event tells it.
        #[test]
        fn the_step_shows_its_choice_and_a_running_step_has_none() {
            use crate::task_app_support::{agent_chose, entered};
            let mut app = on_the_axis();
            read_events(
                &mut app,
                vec![
                    entered(1, "plan"),
                    agent_chose(2, "ready", None),
                    entered(3, "implement"),
                ],
            );
            assert!(choice_ids(&app).is_empty(), "implement is still running");
            press(&mut app, KeyCode::Up);
            draw(&mut app, 120, 30);
            assert_eq!(choice_ids(&app), ["workflow-choice/2"]);
            press(&mut app, KeyCode::Down);
            draw(&mut app, 120, 30);
            assert!(choice_ids(&app).is_empty());
        }

        /// R11, AE4: the cursor of a step survives moving the selection
        /// away and back, and a resize of the terminal.
        #[test]
        fn a_steps_cursor_survives_the_selection_and_a_resize() {
            let mut app = on_the_axis();
            press(&mut app, KeyCode::Enter);
            press(&mut app, KeyCode::Up);
            assert_eq!(selected_entry(&app, "implement").as_deref(), Some("2"));
            press(&mut app, KeyCode::Esc);
            press(&mut app, KeyCode::Up);
            assert_eq!(selected_step(&app, "a").as_deref(), Some("plan #1"));
            press(&mut app, KeyCode::Down);
            assert_eq!(selected_entry(&app, "implement").as_deref(), Some("2"));
            for (width, height) in [(120, 30), (60, 16), (120, 30)] {
                draw(&mut app, width, height);
                assert_eq!(selected_entry(&app, "implement").as_deref(), Some("2"));
            }
        }

        #[test]
        fn new_entries_keep_the_picked_entry_and_the_conversation() {
            let mut app = on_the_axis();
            press(&mut app, KeyCode::Enter);
            press(&mut app, KeyCode::Up);
            assert_eq!(selected_entry(&app, "implement").as_deref(), Some("2"));
            read_step(&mut app, 2, "implement", 3, attempt_read(&["4"], 4, false));
            assert_eq!(selected_entry(&app, "implement").as_deref(), Some("2"));
            assert_eq!(app.step_focus(), StepFocus::Conversation);
        }
    }

    mod not_started {
        use super::*;

        fn flatten(lines: &[ratatui::text::Line<'_>]) -> String {
            lines
                .iter()
                .map(|line| {
                    line.spans
                        .iter()
                        .map(|span| span.content.as_ref())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        }

        /// The runner row counts from the last contact: an idle task's last
        /// snapshot is old, its heartbeats are not. Without a contact time
        /// the row falls back to the snapshot time.
        #[test]
        fn info_shows_the_age_of_the_last_contact_and_falls_back_to_the_snapshot() {
            let mut idle = super::super::task_app_support::with_runner(
                queued("a", 1),
                narsor_engine::domain::ExecutionStatus::Running,
                "review",
            );
            let runner = idle.runner.as_mut().unwrap();
            runner.observed_at = idle.as_of - chrono::Duration::minutes(10);
            runner.last_contact_at = Some(idle.as_of - chrono::Duration::seconds(5));
            let row = |task: &_| {
                flatten(&info::lines(task, &Styles::new(false), false))
                    .lines()
                    .find(|line| line.contains("last contact"))
                    .map(str::to_owned)
                    .expect("a last-contact row")
            };
            assert!(row(&idle).contains("5s ago"), "{}", row(&idle));

            idle.runner.as_mut().unwrap().last_contact_at = None;
            assert!(row(&idle).contains("10m ago"), "{}", row(&idle));
        }

        #[test]
        fn a_queued_task_says_it_has_not_started_and_info_shows_what_it_was_sealed_with() {
            let mut app = app();
            app.load(listing(vec![queued("a", 1), queued("b", 2)], "c"));
            app.list_mut().select("b");
            let task = app.list().selected().unwrap().clone();
            assert_eq!(readiness(&task), Readiness::NotStarted);
            assert_eq!(
                unstarted_message(&task).as_deref(),
                Some("not started yet, queued")
            );

            let text = flatten(&info::lines(&task, &Styles::new(false), false));
            for expected in [
                "Sealed inputs",
                "launch digest",
                "digest",
                "environment",
                "implement-feature v3",
            ] {
                assert!(text.contains(expected), "{expected:?} in\n{text}");
            }

            let mut unassembled = task;
            unassembled.environment_identity = None;
            let text = flatten(&info::lines(&unassembled, &Styles::new(false), false));
            assert!(text.contains("not assembled yet"), "{text}");
        }

        #[tokio::test]
        async fn nothing_is_read_for_a_task_without_an_execution() {
            let mut app = app();
            app.load(listing(vec![queued("a", 1)], "c"));
            app.sync_detail().await;
            assert!(
                app.connection().is_live(),
                "no request was made, so none failed"
            );
            assert!(app
                .detail()
                .view("a")
                .is_none_or(|view| view.progress().timeline().is_none()));
        }

        #[test]
        fn an_archived_task_says_its_storage_went_with_the_archiving() {
            let archived = task("a", "archived", 1);
            assert_eq!(readiness(&archived), Readiness::Archived);
            assert_eq!(
                unstarted_message(&archived).as_deref(),
                Some("storage deleted at archive")
            );
            // *Progress* of a history entry says so only when no run was kept:
            // not while it reads, not when the read failed.
            let mut progress = Progress::default();
            assert_eq!(closed_run_message(&progress), None);
            progress.apply(1, Err("server busy".to_string()));
            assert_eq!(closed_run_message(&progress), None);
            let mut nothing_kept = timeline("a", Vec::new(), None);
            nothing_kept.timeline = None;
            progress.apply(2, Ok(nothing_kept));
            assert_eq!(
                closed_run_message(&progress).as_deref(),
                Some("storage deleted at archive")
            );
            let kept = timeline("a", vec![position("plan", PositionStatus::Succeeded)], None);
            progress.apply(3, Ok(kept));
            assert_eq!(closed_run_message(&progress), None);
            let provisioning = task("b", "provisioning", 2);
            assert_eq!(
                unstarted_message(&provisioning).as_deref(),
                Some("not started yet, queued")
            );
            assert_eq!(unstarted_message(&running("c", 3)), None);
        }

        #[test]
        fn the_queue_line_says_why_a_task_waits() {
            let waiting =
                super::super::task_app_support::waiting_for_capacity(queued("a", 1), 2, 2, 3);
            assert_eq!(queue_text(&waiting), "waits for a slot (2/3)");
            let mut offline = queued("b", 2);
            offline.queue = Some(narsor_engine::controller_protocol::QueueView {
                reason: QueueReason::ControllerOffline,
                message: String::new(),
                since: offline.as_of - chrono::Duration::minutes(4),
            });
            assert_eq!(queue_text(&offline), "controller offline 4m");
            assert_eq!(queue_text(&queued("c", 3)), "queued");
        }
    }

    /// *Conversation* puts a workflow choice after the conversation of the step
    /// entry it followed, before the heading of the next step.
    mod choice_order {
        use super::*;

        use narsor_engine::domain::EventData;
        use narsor_protocol::api::Position;

        use crate::task_app_support::{
            agent_chose, conductor_chose, decided, entered, ev, human_chose, operator_answered,
        };

        fn read(ids: &[&str]) -> AttemptRead {
            AttemptRead {
                entries: ids
                    .iter()
                    .map(|id| {
                        TranscriptEntry::new(
                            TranscriptEntryId::from(*id),
                            vec![format!("line {id}")],
                            id.as_bytes().to_vec(),
                        )
                        .with_header(format!("AGENT · {id}"))
                    })
                    .collect(),
                next_entry: 1,
                closed: true,
                truncated_tail: false,
                complete: true,
                no_record: false,
                source: narsor_engine::controller_protocol::ExecutionEventsSource::Runner,
                recorded_at: None,
            }
        }

        /// A recorded attempt `attempt` of `state`'s `visit`.
        fn recorded(state: &str, visit: u32, attempt: &str) -> Position {
            let mut step = position(state, PositionStatus::Succeeded);
            step.visit = visit;
            step.action_execution_id = Some(attempt.to_string());
            step.conversation = ConversationState::Recorded;
            step
        }

        fn attempts(ids: &[&str]) -> Attempts {
            let mut attempts = Attempts::default();
            for id in ids {
                attempts.apply(id, 1, 0, Ok(read(&["m"])));
            }
            attempts
        }

        /// The transcript as a list of tags: a heading is `step:<attempt>`, a
        /// choice `choice:<sequence>`, an entry its own id.
        fn order(positions: &[Position], attempts: &Attempts, events: &[Event]) -> Vec<String> {
            use narsor::tui::task_app::tabs::conversation::{build_conversation, Scope};
            tags(&build_conversation(Scope::Whole, positions, attempts, events).entries)
        }

        fn tags(entries: &[TranscriptEntry]) -> Vec<String> {
            entries
                .iter()
                .map(|entry| {
                    let id = entry.id.as_str();
                    if let Some(attempt) = id.strip_suffix("/step") {
                        format!("step:{attempt}")
                    } else if let Some(sequence) = id.strip_prefix("workflow-choice/") {
                        format!("choice:{sequence}")
                    } else {
                        id.to_string()
                    }
                })
                .collect()
        }

        fn step_order(
            state: &str,
            visit: u32,
            positions: &[Position],
            attempts: &Attempts,
            events: &[Event],
        ) -> Vec<String> {
            use narsor::tui::task_app::tabs::conversation::{build_conversation, Scope};
            let scope = Scope::Step {
                state_id: state,
                visit,
            };
            build_conversation(scope, positions, attempts, events)
                .entries
                .iter()
                .map(|entry| {
                    let id = entry.id.as_str();
                    match id.strip_prefix("workflow-choice/") {
                        Some(sequence) => format!("choice:{sequence}"),
                        None => id.to_string(),
                    }
                })
                .collect()
        }

        /// AE1: the choice stands after the conversation of `code_review` and
        /// before the heading of the next step in the whole conversation, and
        /// at the end of the step's own.
        #[test]
        fn ae1_a_step_scope_ends_with_the_choice_and_has_no_heading() {
            let positions = vec![recorded("code_review", 1, "c"), recorded("fix", 1, "f")];
            let events = vec![
                entered(1, "code_review"),
                agent_chose(2, "needs_fix", None),
                entered(3, "fix"),
            ];
            let attempts = attempts(&["c", "f"]);
            assert_eq!(
                order(&positions, &attempts, &events),
                ["step:c", "c/m", "choice:2", "step:f", "f/m"]
            );
            assert_eq!(
                step_order("code_review", 1, &positions, &attempts, &events),
                ["c/m", "choice:2"]
            );
            assert_eq!(
                step_order("fix", 1, &positions, &attempts, &events),
                ["f/m"]
            );
        }

        /// AE2: in a loop each entry into the step has only its own choices.
        #[test]
        fn ae2_a_loop_gives_each_entry_its_own_choices() {
            let positions = vec![
                recorded("code_review", 1, "c1"),
                recorded("fix", 1, "f"),
                recorded("code_review", 2, "c2"),
            ];
            let events = vec![
                entered(1, "code_review"),
                agent_chose(2, "needs_fix", None),
                entered(3, "fix"),
                agent_chose(4, "fixed", None),
                entered(5, "code_review"),
                agent_chose(6, "approved", None),
            ];
            let attempts = attempts(&["c1", "f", "c2"]);
            assert_eq!(
                step_order("code_review", 1, &positions, &attempts, &events),
                ["c1/m", "choice:2"]
            );
            assert_eq!(
                step_order("code_review", 2, &positions, &attempts, &events),
                ["c2/m", "choice:6"]
            );
            assert_eq!(
                step_order("fix", 1, &positions, &attempts, &events),
                ["f/m", "choice:4"]
            );
        }

        #[test]
        fn an_entry_the_events_do_not_tell_has_no_choices_in_its_scope() {
            let positions = vec![recorded("plan", 1, "p")];
            let events = vec![agent_chose(1, "a", None)];
            assert_eq!(
                step_order("plan", 1, &positions, &attempts(&["p"]), &events),
                ["p/m"]
            );
        }

        #[test]
        fn every_attempt_of_an_entry_is_in_its_scope_and_a_shared_one_once() {
            let positions = vec![
                recorded("plan", 1, "p1"),
                recorded("plan", 1, "p2"),
                recorded("plan", 1, "p2"),
                recorded("fix", 1, "f"),
            ];
            let events = vec![entered(1, "plan"), entered(2, "fix")];
            assert_eq!(
                step_order(
                    "plan",
                    1,
                    &positions,
                    &attempts(&["p1", "p2", "f"]),
                    &events
                ),
                ["p1/m", "p2/m"]
            );
        }

        #[test]
        fn a_choice_follows_the_conversation_of_its_step_and_precedes_the_next_heading() {
            let positions = vec![
                recorded("plan", 1, "p"),
                recorded("code_review", 1, "r"),
                recorded("fix", 1, "f"),
            ];
            let events = vec![
                entered(1, "plan"),
                entered(2, "code_review"),
                agent_chose(3, "revise", None),
                conductor_chose(4, "fix"),
                entered(5, "fix"),
            ];
            assert_eq!(
                order(&positions, &attempts(&["p", "r", "f"]), &events),
                ["step:p", "p/m", "step:r", "r/m", "choice:3", "choice:4", "step:f", "f/m"]
            );
        }

        #[test]
        fn a_choice_of_a_step_without_a_conversation_stands_between_its_neighbours() {
            let events = vec![
                entered(1, "plan"),
                entered(2, "gate"),
                human_chose(3, "gate", "implement"),
                entered(4, "implement"),
            ];
            let expected = [
                "step:p",
                "p/m",
                "step:step-visit/gate/1",
                "choice:3",
                "step:i",
                "i/m",
            ];
            let attempts = attempts(&["p", "i"]);
            // The gate has no position at all.
            let positions = vec![recorded("plan", 1, "p"), recorded("implement", 1, "i")];
            assert_eq!(order(&positions, &attempts, &events), expected);
            // The gate has a position without a conversation.
            let positions = vec![
                recorded("plan", 1, "p"),
                position("gate", PositionStatus::Succeeded),
                recorded("implement", 1, "i"),
            ];
            assert_eq!(order(&positions, &attempts, &events), expected);
        }

        fn choice_lines(events: &[Event]) -> Vec<String> {
            use narsor::tui::task_app::tabs::conversation::{build_conversation, Scope};
            build_conversation(Scope::Whole, &[], &Attempts::default(), events)
                .entries
                .iter()
                .filter(|entry| entry.id.as_str().starts_with("workflow-choice/"))
                .map(|entry| entry.rendered_lines.join(" "))
                .collect()
        }

        #[test]
        fn an_answer_of_the_conductor_to_the_agent_shows_its_rationale() {
            use narsor::tui::task_app::tabs::conversation::{build_conversation, Scope};
            let events = vec![
                entered(1, "work"),
                ev(
                    2,
                    EventData::ConductorDecision {
                        decision_id: "d2".to_string(),
                        kind: narsor_engine::domain::ConductorDecisionKind::AnswerQuestion,
                        state_id: Some("work".to_string()),
                        output_label: None,
                        episode: None,
                        confidence: Default::default(),
                        rationale: Some("the task names the version".to_string()),
                    },
                ),
            ];
            let conversation = build_conversation(Scope::Whole, &[], &Attempts::default(), &events);
            let answers: Vec<String> = conversation
                .entries
                .iter()
                .filter(|entry| entry.id.as_str().starts_with("conductor-answer/"))
                .map(|entry| entry.rendered_lines.join(" "))
                .collect();
            assert_eq!(answers.len(), 1);
            assert!(
                answers[0].contains("the task names the version"),
                "{answers:?}"
            );
        }

        #[test]
        fn a_users_answer_and_the_decision_it_produced_are_one_user_choice() {
            let events = vec![
                entered(1, "gate"),
                operator_answered(2, Some("check_feedback")),
                decided(3, "rules", "check_feedback"),
            ];
            assert_eq!(
                choice_lines(&events),
                ["user chose the option: check_feedback"]
            );
        }

        #[test]
        fn a_manual_transition_is_one_user_choice() {
            for provider in ["human", "human_override"] {
                let events = vec![
                    entered(1, "gate"),
                    decided(2, provider, "implement"),
                    human_chose(3, "gate", "implement"),
                ];
                assert_eq!(choice_lines(&events), ["user chose the option: implement"]);
            }
        }

        #[test]
        fn a_decision_of_another_provider_stays_the_agents() {
            let events = vec![entered(1, "gate"), decided(2, "rules", "published")];
            assert_eq!(
                choice_lines(&events),
                ["agent · rules chose the option: published"]
            );
        }

        #[test]
        fn the_same_label_chosen_by_the_user_in_two_entries_gives_two_user_choices() {
            let events = vec![
                entered(1, "gate"),
                operator_answered(2, Some("again")),
                decided(3, "rules", "again"),
                entered(4, "gate"),
                operator_answered(5, Some("again")),
                decided(6, "rules", "again"),
            ];
            assert_eq!(
                choice_lines(&events),
                [
                    "user chose the option: again",
                    "user chose the option: again"
                ]
            );
        }

        #[test]
        fn an_answer_without_a_label_shows_nothing_and_its_human_decision_is_the_users() {
            let events = vec![entered(1, "gate"), operator_answered(2, None)];
            assert!(choice_lines(&events).is_empty());
            let events = vec![
                entered(1, "gate"),
                operator_answered(2, None),
                decided(3, "human", "approved"),
            ];
            assert_eq!(choice_lines(&events), ["user chose the option: approved"]);
        }

        #[test]
        fn a_decision_with_another_label_than_the_answer_is_shown_too() {
            let events = vec![
                entered(1, "gate"),
                operator_answered(2, Some("a")),
                decided(3, "rules", "b"),
            ];
            assert_eq!(
                choice_lines(&events),
                [
                    "user chose the option: a",
                    "agent · rules chose the option: b"
                ]
            );
        }

        #[test]
        fn an_answer_does_not_hide_the_decision_of_a_later_entry() {
            let events = vec![
                entered(1, "gate"),
                operator_answered(2, Some("a")),
                entered(3, "review"),
                decided(4, "rules", "a"),
            ];
            assert_eq!(
                choice_lines(&events),
                [
                    "user chose the option: a",
                    "agent · rules chose the option: a"
                ]
            );
        }

        #[test]
        fn a_step_scope_shows_the_user_choice_once_and_no_headings() {
            let positions = vec![recorded("plan", 1, "p")];
            let events = vec![
                entered(1, "plan"),
                operator_answered(2, Some("go")),
                decided(3, "rules", "go"),
            ];
            assert_eq!(
                step_order("plan", 1, &positions, &attempts(&["p"]), &events),
                ["p/m", "choice:2"]
            );
        }

        #[test]
        fn a_gate_between_two_steps_gets_a_heading_before_its_choice() {
            let positions = vec![
                recorded("publish", 1, "p"),
                position("gate", PositionStatus::Succeeded),
                recorded("check", 1, "c"),
            ];
            let events = vec![
                entered(1, "publish"),
                decided(2, "rules", "published"),
                entered(3, "gate"),
                operator_answered(4, Some("check")),
                decided(5, "rules", "check"),
                entered(6, "check"),
            ];
            assert_eq!(
                order(&positions, &attempts(&["p", "c"]), &events),
                [
                    "step:p",
                    "p/m",
                    "choice:2",
                    "step:step-visit/gate/1",
                    "choice:4",
                    "step:c",
                    "c/m"
                ]
            );
            // Rebuilding on the same data gives the same entries.
            let mut conversation = Conversation::new("a");
            conversation.rebuild_with_events(&positions, &attempts(&["p", "c"]), &events);
            let first = tags(conversation.transcript().entries());
            conversation.rebuild_with_events(&positions, &attempts(&["p", "c"]), &events);
            assert_eq!(tags(conversation.transcript().entries()), first);
        }

        #[test]
        fn a_step_with_a_conversation_has_one_heading_and_a_loading_one_none() {
            let positions = vec![recorded("plan", 1, "p")];
            let events = vec![entered(1, "plan")];
            assert_eq!(
                order(&positions, &attempts(&["p"]), &events),
                ["step:p", "p/m"]
            );
            assert!(order(&positions, &Attempts::default(), &events).is_empty());
        }

        #[test]
        fn a_shared_chat_gets_one_heading_and_a_loop_visit_its_number() {
            let positions = vec![
                recorded("plan", 1, "p"),
                recorded("plan", 2, "p"),
                position("gate", PositionStatus::Succeeded),
            ];
            let events = vec![
                entered(1, "plan"),
                entered(2, "plan"),
                entered(3, "gate"),
                entered(4, "gate"),
            ];
            assert_eq!(
                order(&positions, &attempts(&["p"]), &events),
                [
                    "step:p",
                    "p/m",
                    "step:step-visit/gate/1",
                    "step:step-visit/gate/2"
                ]
            );
        }

        #[test]
        fn a_step_heading_starts_with_the_icon_of_its_kind() {
            use narsor::tui::task_app::tabs::conversation::{build_conversation, Scope};
            let positions = vec![crate::task_app_support::of_kind(
                recorded("implement", 1, "i"),
                "agent",
                None,
            )];
            let built = build_conversation(
                Scope::Whole,
                &positions,
                &attempts(&["i"]),
                &[entered(1, "implement")],
            );
            assert_eq!(built.entries[0].header, "── ✨ implement #1 ──");
        }

        #[test]
        fn a_step_heading_without_an_attempt_entry_keeps_the_icon_of_its_kind() {
            use narsor::tui::task_app::tabs::conversation::{build_conversation, Scope};
            let positions = vec![crate::task_app_support::of_kind(
                position("test", PositionStatus::Succeeded),
                "script",
                None,
            )];
            let built = build_conversation(
                Scope::Whole,
                &positions,
                &Attempts::default(),
                &[entered(1, "test")],
            );
            assert_eq!(built.entries[0].header, "── 💻 test #1 ──");
        }

        #[test]
        fn a_profile_step_heading_starts_with_the_scales_icon() {
            use narsor::tui::task_app::tabs::conversation::{build_conversation, Scope};
            let positions = vec![crate::task_app_support::of_kind(
                position("profile", PositionStatus::Succeeded),
                "profile",
                None,
            )];
            let built = build_conversation(
                Scope::Whole,
                &positions,
                &Attempts::default(),
                &[entered(1, "profile")],
            );
            assert_eq!(built.entries[0].header, "── ⚖️ profile #1 ──");
        }

        #[test]
        fn a_gate_heading_reads_the_step_and_its_visit() {
            use narsor::tui::task_app::tabs::conversation::{build_conversation, Scope};
            let events = vec![entered(1, "gate")];
            let built = build_conversation(Scope::Whole, &[], &Attempts::default(), &events);
            assert_eq!(built.entries[0].header, "── gate #1 ──");
        }

        #[test]
        fn each_visit_of_a_loop_keeps_its_own_choice() {
            let positions = vec![
                recorded("code_review", 1, "r1"),
                recorded("fix", 1, "f"),
                recorded("code_review", 2, "r2"),
            ];
            let events = vec![
                entered(1, "code_review"),
                agent_chose(2, "revise", None),
                entered(3, "fix"),
                agent_chose(4, "done", None),
                entered(5, "code_review"),
                agent_chose(6, "approved", None),
            ];
            assert_eq!(
                order(&positions, &attempts(&["r1", "f", "r2"]), &events),
                [
                    "step:r1", "r1/m", "choice:2", "step:f", "f/m", "choice:4", "step:r2", "r2/m",
                    "choice:6"
                ]
            );
        }

        #[test]
        fn the_attempts_of_one_entry_stay_together_and_the_choice_follows_the_last() {
            let positions = vec![
                recorded("implement", 1, "i1"),
                recorded("implement", 1, "i2"),
                recorded("implement", 1, "i3"),
                recorded("code_review", 1, "r"),
            ];
            let events = vec![
                entered(1, "implement"),
                agent_chose(5, "done", None),
                entered(6, "code_review"),
            ];
            assert_eq!(
                order(&positions, &attempts(&["i1", "i2", "i3", "r"]), &events),
                [
                    "step:i1", "i1/m", "step:i2", "i2/m", "step:i3", "i3/m", "choice:5", "step:r",
                    "r/m"
                ]
            );
        }

        #[test]
        fn the_last_choice_ends_the_transcript_and_a_reader_at_the_end_stays_there() {
            let positions = vec![recorded("plan", 1, "p")];
            let attempts = attempts(&["p"]);
            let mut events = vec![entered(1, "plan"), agent_chose(2, "done", None)];
            let mut conversation = Conversation::new("a");
            conversation.transcript_mut().set_viewport(2);
            conversation.rebuild_with_events(&positions, &attempts, &events);
            assert_eq!(
                tags(conversation.transcript().entries()).last().unwrap(),
                "choice:2"
            );
            assert!(conversation.transcript().is_following_end());

            events.push(conductor_chose(3, "again"));
            conversation.rebuild_with_events(&positions, &attempts, &events);
            assert_eq!(
                tags(conversation.transcript().entries()).last().unwrap(),
                "choice:3"
            );
            assert!(conversation.transcript().is_following_end());
        }

        #[test]
        fn a_choice_before_every_entry_stands_before_the_first_heading() {
            let positions = vec![recorded("plan", 1, "p")];
            let events = vec![
                agent_chose(1, "early", None),
                entered(2, "plan"),
                agent_chose(3, "done", None),
            ];
            assert_eq!(
                order(&positions, &attempts(&["p"]), &events),
                ["choice:1", "step:p", "p/m", "choice:3"]
            );
        }

        #[test]
        fn choices_of_one_entry_keep_the_order_of_their_sequence() {
            let positions = vec![recorded("plan", 1, "p")];
            let events = vec![
                conductor_chose(4, "b"),
                agent_chose(3, "a", None),
                entered(1, "plan"),
            ];
            assert_eq!(
                order(&positions, &attempts(&["p"]), &events),
                ["step:p", "p/m", "choice:3", "choice:4"]
            );
        }

        #[test]
        fn without_step_entries_the_choices_stay_at_the_end() {
            let positions = vec![recorded("plan", 1, "p"), recorded("fix", 1, "f")];
            let events = vec![agent_chose(1, "a", None), conductor_chose(2, "b")];
            assert_eq!(
                order(&positions, &attempts(&["p", "f"]), &events),
                ["step:p", "p/m", "step:f", "f/m", "choice:1", "choice:2"]
            );
            assert_eq!(
                order(&positions, &attempts(&["p", "f"]), &[]),
                ["step:p", "p/m", "step:f", "f/m"]
            );
        }

        #[test]
        fn a_choice_keeps_its_text_header_and_id() {
            let positions = vec![recorded("plan", 1, "p")];
            let events = vec![entered(1, "plan"), agent_chose(2, "done", None)];
            let mut conversation = Conversation::new("a");
            conversation.rebuild_with_events(&positions, &attempts(&["p"]), &events);
            let choice = conversation.transcript().entries().last().unwrap();
            assert_eq!(choice.id.as_str(), "workflow-choice/2");
            assert!(
                choice.header.starts_with("WORKFLOW CHOICE · "),
                "{choice:?}"
            );
            assert_eq!(
                choice.rendered_lines,
                ["agent · claude chose the option: done".to_string()]
            );
        }

        #[test]
        fn only_a_choice_is_marked_as_a_workflow_choice() {
            let positions = vec![recorded("plan", 1, "p")];
            let events = vec![
                entered(1, "plan"),
                agent_chose(2, "done", None),
                conductor_chose(3, "next"),
                human_chose(4, "plan", "fix"),
            ];
            let mut conversation = Conversation::new("a");
            conversation.rebuild_with_events(&positions, &attempts(&["p"]), &events);
            for entry in conversation.transcript().entries() {
                assert_eq!(
                    entry.workflow_choice,
                    entry.id.as_str().starts_with("workflow-choice/"),
                    "{entry:?}"
                );
            }
            assert_eq!(
                conversation
                    .transcript()
                    .entries()
                    .iter()
                    .filter(|entry| entry.workflow_choice)
                    .count(),
                3
            );
        }

        #[test]
        fn an_agents_choice_shows_its_reason_without_control_characters() {
            let positions = vec![recorded("plan", 1, "p")];
            let events = vec![
                entered(1, "plan"),
                ev(
                    2,
                    EventData::DecisionMade {
                        provider: "claude".to_string(),
                        output_label: "plan_ready".to_string(),
                        reasoning: Some("Plan gotowy\u{1b}[31m, testy opisane.".to_string()),
                    },
                ),
            ];
            let mut conversation = Conversation::new("a");
            conversation.rebuild_with_events(&positions, &attempts(&["p"]), &events);
            let choice = conversation.transcript().entries().last().unwrap();
            assert_eq!(
                choice.rendered_lines,
                [
                    "agent · claude chose the option: plan_ready".to_string(),
                    "rationale: Plan gotowy[31m, testy opisane.".to_string()
                ]
            );
        }

        #[test]
        fn an_unread_attempt_is_loading_and_its_choices_are_kept() {
            let positions = vec![recorded("plan", 1, "p"), recorded("fix", 1, "f")];
            let events = vec![
                entered(1, "plan"),
                agent_chose(2, "revise", None),
                entered(3, "fix"),
            ];
            use narsor::tui::task_app::tabs::conversation::{build_conversation, Scope};
            let built = build_conversation(Scope::Whole, &positions, &attempts(&["p"]), &events);
            assert!(built.loading);
            assert_eq!(tags(&built.entries), ["step:p", "p/m", "choice:2"]);
        }
    }

    mod events_and_conversation {
        use super::*;

        fn open_tab(app: &mut TaskApp, tab: DetailTab) {
            while app.detail().tab() != tab {
                press(app, KeyCode::Char(']'));
            }
        }

        #[test]
        fn a_failed_events_read_is_a_message_in_the_tab_and_not_a_lost_connection() {
            let mut app = details_app();
            open_tab(&mut app, DetailTab::Events);
            app.on_detail_read(
                "a",
                1,
                DetailRead::Events {
                    after: 0,
                    result: Err(ClientError::Degraded {
                        code: "runner_timeout".into(),
                        message: "the runner did not answer in time".into(),
                        retry_after: None,
                    }),
                },
            );
            let events = app.detail().view("a").unwrap().events();
            assert_eq!(events.failure(), Some("the runner did not answer in time"));
            assert!(app.connection().is_live());
            assert!(app.mutation_allowed());

            // An unreachable server is another matter.
            app.on_detail_read(
                "a",
                1,
                DetailRead::Events {
                    after: 0,
                    result: Err(ClientError::Unavailable("refused".into())),
                },
            );
            assert!(!app.connection().is_live());
        }

        #[test]
        fn unavailable_events_keep_the_reason_and_what_was_read_before() {
            let mut app = details_app();
            let available = |events| {
                Ok(ExecutionEventsResponse::Available {
                    events,
                    has_more: false,
                    source: ExecutionEventsSource::Runner,
                })
            };
            app.on_detail_read(
                "a",
                1,
                DetailRead::Events {
                    after: 0,
                    result: available(execution_events(3)),
                },
            );
            app.on_detail_read(
                "a",
                2,
                DetailRead::Events {
                    after: 3,
                    result: Ok(ExecutionEventsResponse::Unavailable {
                        reason: ConversationUnavailableReason::RunnerUnreachable,
                        message: "the runner has not been heard from lately".into(),
                    }),
                },
            );
            let events = app.detail().view("a").unwrap().events();
            assert_eq!(events.events().len(), 3);
            assert!(matches!(
                events.availability(),
                Availability::Unavailable {
                    reason: ConversationUnavailableReason::RunnerUnreachable,
                    ..
                }
            ));
        }

        #[test]
        fn events_are_appended_after_the_last_sequence_and_the_cursor_follows_the_end() {
            let mut app = details_app();
            let page = |events: Vec<Event>, has_more| {
                Ok(ExecutionEventsResponse::Available {
                    events,
                    has_more,
                    source: ExecutionEventsSource::Storage,
                })
            };
            app.on_detail_read(
                "a",
                1,
                DetailRead::Events {
                    after: 0,
                    result: page(execution_events(3), true),
                },
            );
            let events = app.detail().view("a").unwrap().events();
            assert!(events.has_more());
            assert_eq!(events.after(), 3);
            assert_eq!(events.cursor(), 2);
            app.on_detail_read(
                "a",
                1,
                DetailRead::Events {
                    after: 3,
                    result: page(execution_events(6)[3..].to_vec(), false),
                },
            );
            let events = app.detail().view("a").unwrap().events();
            assert_eq!(events.events().len(), 6);
            assert_eq!(
                events.cursor(),
                5,
                "a cursor on the last event stays on the last"
            );
        }

        #[test]
        fn v_opens_the_detail_of_the_event_and_ctrl_v_the_raw_rows() {
            let mut app = details_app();
            open_tab(&mut app, DetailTab::Events);
            app.on_detail_read(
                "a",
                1,
                DetailRead::Events {
                    after: 0,
                    result: Ok(ExecutionEventsResponse::Available {
                        events: execution_events(3),
                        has_more: false,
                        source: ExecutionEventsSource::Runner,
                    }),
                },
            );
            ch(&mut app, 'v');
            assert!(app.detail().view("a").unwrap().events().is_detail_open());
            ch(&mut app, 'v');
            assert!(!app.detail().view("a").unwrap().events().is_detail_open());
            app.on_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL));
            assert!(app.detail().view("a").unwrap().events().is_raw());
            press(&mut app, KeyCode::Home);
            assert_eq!(app.detail().view("a").unwrap().events().cursor(), 0);
        }

        fn entry(id: &str, text: &str) -> TranscriptEntry {
            TranscriptEntry::new(
                TranscriptEntryId::from(id),
                vec![text.to_string()],
                text.as_bytes().to_vec(),
            )
            .with_header(format!("AGENT · {id}"))
        }

        fn read(entries: Vec<TranscriptEntry>) -> AttemptRead {
            AttemptRead {
                entries,
                next_entry: 3,
                closed: true,
                truncated_tail: false,
                complete: true,
                no_record: false,
                source: narsor_engine::controller_protocol::ExecutionEventsSource::Runner,
                recorded_at: None,
            }
        }

        fn three_steps() -> Vec<narsor_protocol::api::Position> {
            let recorded = |state: &str| {
                let mut step = position(state, PositionStatus::Succeeded);
                step.conversation = ConversationState::Recorded;
                step
            };
            vec![
                recorded("plan"),
                position("script", PositionStatus::Succeeded),
                recorded("edit"),
            ]
        }

        fn texts(conversation: &Conversation) -> Vec<String> {
            conversation
                .transcript()
                .logical_lines()
                .into_iter()
                .map(|line| line.text)
                .collect()
        }

        #[test]
        fn the_conversation_is_the_newest_step_and_the_strip_lists_the_steps_newest_first() {
            let positions = three_steps();
            let mut attempts = Attempts::default();
            attempts.apply(
                "act-plan",
                1,
                0,
                Ok(read(vec![entry("1", "plan one"), entry("2", "plan two")])),
            );
            let mut conversation = Conversation::new("a");
            conversation.rebuild(&positions, &attempts);
            let labels: Vec<&str> = conversation
                .steps()
                .iter()
                .map(|step| step.label.as_str())
                .collect();
            assert_eq!(labels, ["edit #1", "script #1", "plan #1"]);
            assert_eq!(conversation.selected_step(), Some("edit #1"));
            assert!(conversation.is_loading(), "act-edit was not read yet");
            assert!(conversation.transcript().entries().is_empty());

            attempts.apply("act-edit", 1, 0, Ok(read(vec![entry("1", "edit one")])));
            conversation.rebuild(&positions, &attempts);
            assert!(!conversation.is_loading());
            let lines = texts(&conversation);
            assert!(
                lines.iter().any(|line| line.contains("edit one")),
                "{lines:?}"
            );
            assert!(
                !lines
                    .iter()
                    .any(|line| line.contains("plan one") || line.contains("#1")),
                "only the step, with no heading: {lines:?}"
            );
        }

        #[test]
        fn left_and_right_walk_the_strip_and_show_only_the_selected_step() {
            let positions = three_steps();
            let mut attempts = Attempts::default();
            attempts.apply("act-plan", 1, 0, Ok(read(vec![entry("1", "plan one")])));
            attempts.apply("act-edit", 1, 0, Ok(read(vec![entry("1", "edit one")])));
            let mut conversation = Conversation::new("a");
            conversation.rebuild(&positions, &attempts);

            assert!(!conversation.select_newer(), "the newest is selected");
            assert!(conversation.select_older());
            assert!(conversation.select_older());
            assert!(!conversation.select_older(), "the oldest is selected");
            assert_eq!(conversation.selected_step(), Some("plan #1"));
            assert!(!conversation.follows());
            conversation.rebuild(&positions, &attempts);
            let lines = texts(&conversation);
            assert!(
                lines.iter().any(|line| line.contains("plan one")),
                "{lines:?}"
            );
            assert!(
                !lines.iter().any(|line| line.contains("edit one")),
                "{lines:?}"
            );

            attempts.apply(
                "act-plan",
                2,
                1,
                Err(ReadFailure::Failed("the runner did not answer".into())),
            );
            conversation.rebuild(&positions, &attempts);
            assert_eq!(
                conversation.failure().expect("the failure").detail(),
                "the runner did not answer"
            );
            assert_eq!(
                conversation.transcript().entries().len(),
                1,
                "what was read stays"
            );
        }

        #[test]
        fn each_step_keeps_its_own_reader_across_switches() {
            let positions = three_steps();
            let mut attempts = Attempts::default();
            attempts.apply(
                "act-plan",
                1,
                0,
                Ok(read(vec![entry("1", "plan one"), entry("2", "plan two")])),
            );
            attempts.apply("act-edit", 1, 0, Ok(read(vec![entry("1", "edit one")])));
            let mut conversation = Conversation::new("a");
            conversation.rebuild(&positions, &attempts);
            conversation.select_older();
            conversation.select_older();
            conversation.rebuild(&positions, &attempts);
            narsor::tui::task_app::tabs::conversation::transcript_action(
                conversation.transcript_mut(),
                narsor::tui::keymap::Action::Top,
            );
            let picked = conversation.transcript().selected_entry().cloned();
            conversation
                .transcript_mut()
                .toggle_expanded(picked.as_ref().unwrap());

            conversation.select_newer();
            conversation.select_newer();
            conversation.rebuild(&positions, &attempts);
            assert_eq!(conversation.selected_step(), Some("edit #1"));
            conversation.select_older();
            conversation.select_older();
            conversation.rebuild(&positions, &attempts);
            assert_eq!(conversation.transcript().selected_entry().cloned(), picked);
            assert!(conversation
                .transcript()
                .is_expanded(picked.as_ref().unwrap()));
        }

        #[test]
        fn a_selected_step_that_is_gone_gives_way_to_the_newest() {
            let mut positions = three_steps();
            let attempts = Attempts::default();
            let mut conversation = Conversation::new("a");
            conversation.rebuild(&positions, &attempts);
            conversation.select_older();
            conversation.select_older();
            assert_eq!(conversation.selected_step(), Some("plan #1"));
            positions.remove(0);
            conversation.rebuild(&positions, &attempts);
            assert_eq!(conversation.selected_step(), Some("edit #1"));
            assert!(!conversation.follows(), "following stays off");

            conversation.rebuild(&[], &attempts);
            assert_eq!(conversation.selected_step(), None);
            assert!(conversation.transcript().entries().is_empty());
        }

        #[test]
        fn following_keeps_the_newest_step_until_a_step_is_picked_by_hand() {
            let mut positions = three_steps();
            let attempts = Attempts::default();
            let mut conversation = Conversation::new("a");
            conversation.rebuild(&positions, &attempts);
            assert!(conversation.follows(), "a new tab follows");
            positions.push(position("review", PositionStatus::InProgress));
            conversation.rebuild(&positions, &attempts);
            assert_eq!(conversation.selected_step(), Some("review #1"));

            conversation.select_older();
            conversation.select_newer();
            assert!(
                !conversation.follows(),
                "back on the newest by hand is not following"
            );
            positions.push(position("merge", PositionStatus::InProgress));
            conversation.rebuild(&positions, &attempts);
            assert_eq!(
                conversation.selected_step(),
                Some("review #1"),
                "a picked step stays"
            );

            assert!(conversation.toggle_follow());
            conversation.rebuild(&positions, &attempts);
            assert_eq!(conversation.selected_step(), Some("merge #1"));
            assert!(conversation.transcript().is_following_end());
            positions.push(position("deploy", PositionStatus::InProgress));
            conversation.rebuild(&positions, &attempts);
            assert_eq!(conversation.selected_step(), Some("deploy #1"));

            assert!(!conversation.toggle_follow());
            assert!(!conversation.follows());
        }

        #[test]
        fn scrolling_up_in_the_conversation_ends_the_following() {
            let positions = three_steps();
            let mut attempts = Attempts::default();
            attempts.apply(
                "act-edit",
                1,
                0,
                Ok(read(vec![entry("1", "edit one"), entry("2", "edit two")])),
            );
            let mut conversation = Conversation::new("a");
            conversation.rebuild(&positions, &attempts);
            assert!(conversation.follows());
            conversation.read(narsor::tui::keymap::Action::Top);
            assert!(!conversation.follows());

            conversation.toggle_follow();
            conversation.rebuild(&positions, &attempts);
            assert!(conversation.follows());
            assert!(
                conversation.transcript().is_following_end(),
                "back at the newest entry"
            );
        }

        #[test]
        fn the_arrows_in_the_conversation_tab_change_the_step() {
            let mut app = details_app();
            open_tab(&mut app, DetailTab::Conversation);
            let selected = |app: &TaskApp| {
                app.detail()
                    .view("a")
                    .unwrap()
                    .conversation()
                    .selected_step()
                    .map(str::to_string)
            };
            let positions = ["plan", "edit"]
                .iter()
                .map(|state| position(state, PositionStatus::Succeeded))
                .collect();
            app.on_detail_reads(
                "a",
                1,
                vec![DetailRead::Timeline(Ok(timeline(
                    "a",
                    positions,
                    Some("edit #1"),
                )))],
            );
            assert_eq!(selected(&app).as_deref(), Some("edit #1"));
            press(&mut app, KeyCode::Right);
            assert_eq!(selected(&app).as_deref(), Some("plan #1"));
            press(&mut app, KeyCode::Left);
            assert_eq!(selected(&app).as_deref(), Some("edit #1"));
            assert_eq!(app.detail().tab(), DetailTab::Conversation);
        }

        #[test]
        fn keys_scroll_expand_and_switch_to_the_raw_view_of_the_conversation() {
            let mut app = details_app();
            open_tab(&mut app, DetailTab::Conversation);
            // No transcript yet: keys are harmless.
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::PageDown);
            press(&mut app, KeyCode::End);
            ch(&mut app, 'v');
            assert_eq!(app.detail().tab(), DetailTab::Conversation);
        }
    }

    mod relay {
        use super::*;

        /// Any other reason is shown with what was read last, and is not asked
        /// again until the task changes.
        #[test]
        fn an_unavailable_answer_with_another_reason_keeps_the_last_events_and_does_not_retry() {
            let now = std::time::Instant::now();
            let later = now + std::time::Duration::from_secs(3600);
            let mut events = narsor::tui::task_app::tabs::events::Events::default();
            events.apply_at(
                1,
                0,
                Ok(ExecutionEventsResponse::Available {
                    events: execution_events(2),
                    has_more: false,
                    source: ExecutionEventsSource::Runner,
                }),
                now,
            );
            events.apply_at(
                1,
                2,
                Ok(ExecutionEventsResponse::Unavailable {
                    reason: ConversationUnavailableReason::Archived,
                    message: "the task is archived".to_string(),
                }),
                now,
            );
            assert_eq!(events.events().len(), 2, "the last snapshot stays");
            assert!(!events.is_starting());
            assert!(!events.needs_read_at(1, later), "no loop");
            assert!(events.needs_read_at(2, now), "a new revision reads again");
            match events.availability() {
                Availability::Unavailable { reason, message } => {
                    assert_eq!(*reason, ConversationUnavailableReason::Archived);
                    assert_eq!(message, "the task is archived");
                }
                other => panic!("expected the reason, got {other:?}"),
            }

            let mut attempts = narsor::tui::task_app::tabs::conversation::Attempts::default();
            attempts.apply_at(
                "act-1",
                1,
                0,
                Err(ReadFailure::Unavailable("it cannot be read".to_string())),
                now,
            );
            assert!(!attempts.needs_read_at("act-1", 1, later), "no loop");
        }

        #[test]
        fn the_conductor_of_a_task_whose_reader_is_starting_loads_and_is_asked_again() {
            use narsor::tui::task_app::tabs::conductor::{Conductor, Standing};
            let now = std::time::Instant::now();
            let later = now + std::time::Duration::from_secs(60);
            let mut conductor = Conductor::new("task-1");
            conductor.apply(
                1,
                now,
                Ok(
                    narsor::controller_protocol::ConductorReadResponse::Unavailable {
                        reason: ConversationUnavailableReason::ReaderStarting,
                        message: "starting".to_string(),
                    },
                ),
            );
            assert!(conductor.is_starting());
            assert!(conductor.note().is_none());
            assert!(!conductor.needs_read(1, now), "no read without a pause");
            assert!(conductor.needs_read(1, later));
            let mut task = running("task-1", 1);
            task.runner = None;
            assert!(matches!(conductor.standing(&task), Standing::Loading));

            conductor.apply(
                1,
                later,
                Ok(
                    narsor::controller_protocol::ConductorReadResponse::Unavailable {
                        reason: ConversationUnavailableReason::Paused,
                        message: "paused".to_string(),
                    },
                ),
            );
            assert!(!conductor.is_starting());
            assert_eq!(conductor.note(), Some("paused"));
            assert!(!conductor.needs_read(1, later + std::time::Duration::from_secs(3600)));
        }
    }

    mod odds_and_ends {
        use super::*;

        #[test]
        fn ages_use_the_largest_whole_unit() {
            assert_eq!(short_age(-5), "0s");
            assert_eq!(short_age(45), "45s");
            assert_eq!(short_age(240), "4m");
            assert_eq!(short_age(3 * 3600 + 59), "3h");
            assert_eq!(short_age(2 * 86400), "2d");
        }

        #[test]
        fn hyperlinks_are_only_for_terminals_known_to_draw_them() {
            let env = |pairs: &'static [(&'static str, &'static str)]| {
                move |name: &str| {
                    pairs
                        .iter()
                        .find(|(key, _)| *key == name)
                        .map(|(_, value)| (*value).to_string())
                }
            };
            assert!(hyperlinks_supported(env(&[("TERM_PROGRAM", "iTerm.app")])));
            assert!(hyperlinks_supported(env(&[("WT_SESSION", "x")])));
            assert!(hyperlinks_supported(env(&[("VTE_VERSION", "6800")])));
            assert!(hyperlinks_supported(env(&[("TERM", "xterm-kitty")])));
            assert!(!hyperlinks_supported(env(&[("VTE_VERSION", "4000")])));
            assert!(!hyperlinks_supported(env(&[("TERM", "xterm-256color")])));
            assert!(!hyperlinks_supported(env(&[
                ("TERM", "dumb"),
                ("WT_SESSION", "x")
            ])));
        }

        #[test]
        fn the_areas_leave_room_for_a_panel_at_the_bottom() {
            let area = ratatui::layout::Rect::new(10, 2, 80, 20);
            let plain = detail::areas(area, 4, 0);
            assert_eq!(plain.header.height, 4);
            assert_eq!(plain.tabs.y, area.y + 4);
            assert_eq!(plain.content.y, area.y + 6);
            assert_eq!(plain.content.height, 14);
            assert_eq!(plain.panel, None);

            let with_panel = detail::areas(area, 4, 6);
            assert_eq!(with_panel.content.height, 7);
            let panel = with_panel.panel.expect("a panel");
            assert_eq!((panel.y, panel.height), (area.y + 14, 6));
            assert_eq!(
                panel.y - (with_panel.content.y + with_panel.content.height),
                1
            );
            assert_eq!(
                detail::areas(area, 4, 40).content.height,
                1,
                "the content keeps a row"
            );

            let minimum = ratatui::layout::Rect::new(0, 0, 60, 16);
            let with_notice = detail::areas(minimum, 5, 8);
            assert_eq!(with_notice.header.height, 5);
            assert_eq!(with_notice.tabs.height, 2);
            assert_eq!(with_notice.panel.expect("panel").height, 7);
            assert_eq!(with_notice.content.height, 1);

            let without_notice = detail::areas(minimum, 4, 9);
            assert_eq!(without_notice.panel.expect("panel").height, 8);
            assert_eq!(without_notice.content.height, 1);
        }

        #[test]
        fn the_details_of_a_task_that_left_the_list_are_forgotten() {
            let mut app = details_app();
            read_timeline_for(&mut app, "b");
            assert!(app.detail().view("b").is_some());
            app.load(listing(vec![titled(running("a", 1), "NAR-1")], "d"));
            assert!(app.detail().view("b").is_none());
        }

        fn read_timeline_for(app: &mut TaskApp, id: &str) {
            app.on_detail_read(
                id,
                1,
                DetailRead::Timeline(Ok(timeline(
                    id,
                    vec![position("plan", PositionStatus::Succeeded)],
                    None,
                ))),
            );
        }
    }

    mod tab_keys {
        use super::*;

        use narsor::tui::keymap::{self, Action, Context, Stack};

        fn screen(app: &mut TaskApp, width: u16, height: u16) -> String {
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| {
                    narsor::tui::task_app::layout::render(
                        frame,
                        app,
                        &Styles::new(false),
                        std::time::Instant::now(),
                    )
                })
                .unwrap();
            let buffer = terminal.backend().buffer().clone();
            buffer
                .content()
                .chunks(usize::from(width))
                .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
                .collect::<Vec<_>>()
                .join("\n")
        }

        #[test]
        fn brackets_switch_the_tabs_and_wrap_round() {
            let mut app = details_app();
            assert_eq!(app.detail().tab(), DetailTab::Conversation);
            ch(&mut app, ']');
            assert_eq!(app.detail().tab(), DetailTab::Progress);
            ch(&mut app, ']');
            assert_eq!(app.detail().tab(), DetailTab::Events);
            ch(&mut app, '[');
            ch(&mut app, '[');
            assert_eq!(app.detail().tab(), DetailTab::Conversation);
            ch(&mut app, '[');
            assert_eq!(app.detail().tab(), DetailTab::Info, "wraps round");
            ch(&mut app, ']');
            assert_eq!(app.detail().tab(), DetailTab::Conversation, "wraps round");
        }

        #[test]
        fn progress_has_the_axis_layer_and_every_other_tab_the_reading_one() {
            let mut app = progress_app();
            assert_eq!(
                app.key_context(),
                Stack::layered(Context::Axis, Context::Details)
            );
            for tab in [DetailTab::Events, DetailTab::Info] {
                app.detail_mut().set_tab(tab);
                assert_eq!(
                    app.key_context(),
                    Stack::layered(Context::Reading, Context::Details),
                    "{tab:?}"
                );
            }
            app.detail_mut().set_tab(DetailTab::Conductor);
            assert_eq!(
                app.key_context(),
                Stack::layered(Context::Conductor, Context::Details)
            );
            app.detail_mut().set_tab(DetailTab::Conversation);
            assert_eq!(
                app.key_context(),
                Stack::layered(Context::AgentConversation, Context::Details)
            );
            // Reading the conversation: the keys of the tab, as before.
            app.detail_mut().set_tab(DetailTab::Conversation);
            for (key, action) in [
                (KeyCode::Down, Action::Down),
                (KeyCode::Enter, Action::Expand),
                (KeyCode::Char('v'), Action::NextConversationView),
                (KeyCode::Char('r'), Action::RawEntry),
                (KeyCode::Esc, Action::Back),
            ] {
                assert_eq!(
                    keymap::lookup(app.key_context(), &KeyEvent::from(key)),
                    Some(action)
                );
            }
            press(&mut app, KeyCode::Esc);
            assert_eq!(app.focus(), Focus::List);
        }

        #[test]
        fn on_the_axis_j_picks_the_step_and_enter_stays_on_it() {
            let mut app = progress_app();
            read_timeline(&mut app, "a", 1, &["plan", "edit", "review"], "review #1");
            press(&mut app, KeyCode::Up);
            assert_eq!(selected_step(&app, "a").as_deref(), Some("edit #1"));
            press(&mut app, KeyCode::Enter);
            press(&mut app, KeyCode::Right);
            press(&mut app, KeyCode::PageDown);
            assert_eq!(selected_step(&app, "a").as_deref(), Some("edit #1"));
            assert_eq!(app.detail().tab(), DetailTab::Progress);
            assert_eq!(app.focus(), Focus::Details);
            press(&mut app, KeyCode::Esc);
            assert_eq!(app.focus(), Focus::List);
        }

        #[test]
        fn the_bar_of_the_axis_offers_the_step_conversation() {
            let mut app = progress_app();
            let screen = screen(&mut app, 120, 30);
            assert_eq!(screen.lines().last().unwrap().trim(), "? help", "{screen}");
            assert!(!screen.contains("expand"), "{screen}");
        }

        #[test]
        fn the_arrows_do_not_switch_the_tabs() {
            let mut app = details_app();
            app.detail_mut().set_tab(DetailTab::Info);
            press(&mut app, KeyCode::Right);
            assert_eq!(app.detail().tab(), DetailTab::Info);
            press(&mut app, KeyCode::Left);
            assert_eq!(app.detail().tab(), DetailTab::Info);
        }
    }
}

/// U10: the panel "Waiting for you". The first group characterises the form
/// semantics of the old `InputForm`, `ProblemForm` and `FailureForm`
/// (`3f3dab2`, `4ca1e73`, `2a9c6f2`, `9c6af7f`, `c7f3f0d`) on the new panel;
/// the rest is what the panel adds. Nothing here starts a daemon.
mod task_app_waiting {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use serde_json::{json, Value};

    use narsor::api::{ApiClient, ClientError};
    use narsor::tui::chooser::ChooserFocus;
    use narsor::tui::task_app::detail::DetailRead;
    use narsor::tui::task_app::notify::Severity;
    use narsor::tui::task_app::panel::{AnswerRequest, Submit};
    use narsor::tui::task_app::{Focus, Request, TaskApp};
    use narsor_engine::engine::actions::human::HumanInputAction;
    use narsor_engine::engine::PositionStatus;
    use narsor_engine::orchestration::{
        AttentionKind, OperatorCommand, OwnerCommand, RunnerState, TaskEventKind,
    };
    use narsor_protocol::controller::ConductorView;
    use narsor_protocol::controller::{
        ConductorReadResponse, ExecutionEventsSource, StepKind, StepView,
    };

    use super::task_app_support::{
        event, listing, position, task, timeline, titled, waiting_on, with_controller,
        with_pending, with_runner,
    };
    use narsor_engine::domain::ExecutionStatus;

    fn app() -> TaskApp {
        TaskApp::new(
            ApiClient::new("127.0.0.1:9".parse().unwrap(), "token"),
            "local",
            None,
        )
    }

    /// One key. An `Enter` that asks for the confirmation of a send is
    /// answered with the `Enter` of the window, so a test that says "Enter
    /// sends" still reads so; the window itself is tested with `on_key`.
    fn press(app: &mut TaskApp, code: KeyCode) -> Request {
        let request = app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
        if code == KeyCode::Enter && request == Request::None && app.form_confirming() {
            return app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        }
        request
    }

    fn ch(app: &mut TaskApp, character: char) -> Request {
        press(app, KeyCode::Char(character))
    }

    fn typed(app: &mut TaskApp, text: &str) {
        for character in text.chars() {
            ch(app, character);
        }
    }

    fn shift_delete(app: &mut TaskApp) -> Request {
        app.on_key(KeyEvent::new(KeyCode::Delete, KeyModifiers::SHIFT))
    }

    fn sent(request: Request) -> AnswerRequest {
        match request {
            Request::Answer(answer) => *answer,
            other => panic!("an answer was expected, got {other:?}"),
        }
    }

    fn delivery(request: Request) -> narsor_protocol::api::HumanInputDeliveryDto {
        match sent(request).submit {
            Submit::Input { delivery, .. } => *delivery,
            other => panic!("an input was expected, got {other:?}"),
        }
    }

    fn running(id: &str, rank: u32) -> narsor_engine::controller_protocol::TaskSummary {
        with_runner(
            with_controller(task(id, "running", rank)),
            ExecutionStatus::InputNeeded,
            "review_scope",
        )
    }

    /// An app whose only task `a` waits; the panel is open on its actions.
    fn opened(task: narsor_engine::controller_protocol::TaskSummary) -> TaskApp {
        let mut app = app();
        app.load(listing(vec![titled(task, "NAR-12")], "c"));
        ch(&mut app, ' ');
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.focus(), Focus::Details);
        assert!(
            app.panel_focused(),
            "Enter on a waiting task opens its panel"
        );
        app
    }

    #[test]
    fn tab_and_shift_tab_leave_the_waiting_panel_visible() {
        for key in [KeyCode::Tab, KeyCode::BackTab] {
            let mut app = opened(waiting_on(
                running("a", 1),
                AttentionKind::Problem,
                "review",
                None,
            ));
            press(&mut app, key);
            assert!(!app.panel_focused(), "{key:?} returns focus to the details");
            assert!(
                !app.detail().view("a").unwrap().waiting().is_collapsed(),
                "changing focus leaves the waiting panel visible"
            );
        }
    }

    #[test]
    fn tab_from_task_details_reenters_the_waiting_panel() {
        let mut app = opened(waiting_on(
            running("a", 1),
            AttentionKind::Problem,
            "review",
            None,
        ));
        press(&mut app, KeyCode::Tab);
        assert!(!app.panel_focused());
        press(&mut app, KeyCode::Tab);
        assert!(app.panel_focused());
        assert!(!app.detail().view("a").unwrap().waiting().is_collapsed());
    }

    fn chooser_of(app: &TaskApp) -> &narsor::tui::chooser::Chooser {
        app.detail()
            .view("a")
            .expect("details")
            .waiting()
            .chooser()
            .expect("a panel")
    }

    fn composer_of(app: &TaskApp) -> &narsor::tui::chooser::Chooser {
        app.detail()
            .view("a")
            .expect("details")
            .waiting()
            .composer()
            .expect("a text composer")
    }

    fn selected_label(app: &TaskApp) -> String {
        chooser_of(app)
            .selected_item()
            .expect("an entry")
            .label
            .clone()
    }

    fn enter_until_answer(app: &mut TaskApp) -> Request {
        let task_id = app.list().selected_id().expect("selected task");
        let fields = app
            .detail()
            .view(task_id)
            .and_then(|view| view.waiting().chooser())
            .and_then(|chooser| chooser.selected_item())
            .map_or(0, |item| item.fields.len());
        let mut request = Request::None;
        for _ in 0..=fields {
            request = press(app, KeyCode::Enter);
            if request != Request::None {
                break;
            }
        }
        request
    }

    fn enter_until_error(app: &mut TaskApp) -> bool {
        for _ in 0..8 {
            let request = press(app, KeyCode::Enter);
            let task_id = app.list().selected_id().expect("selected task");
            let waiting = app.detail().view(task_id).unwrap().waiting();
            let field_error = waiting.chooser().is_some_and(|chooser| {
                chooser
                    .items()
                    .iter()
                    .any(|item| item.fields.iter().any(|field| field.error().is_some()))
            });
            if waiting.error().is_some() || field_error {
                return true;
            }
            if request != Request::None {
                return false;
            }
        }
        false
    }

    fn screen(app: &mut TaskApp, width: u16, height: u16) -> String {
        use narsor::tui::style::Styles;
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| {
                narsor::tui::task_app::layout::render(
                    frame,
                    app,
                    &Styles::new(false),
                    std::time::Instant::now(),
                )
            })
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        buffer
            .content()
            .chunks(usize::from(width))
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    // -- forms -------------------------------------------------------------

    /// A gate with a resume comment: only `revise` resumes the agent.
    fn gate(episode: &str) -> Value {
        json!({
            "execution_id": "exec-1",
            "state_id": "review_scope",
            "action_execution_id": "act-7",
            "instruction": "Czy zakres zmian obejmuje też migrację danych?",
            "question": "Czy migracja wchodzi w zakres?",
            "fields": [{ "name": "comment", "type": "text", "required": true }],
            "outputs": [
                { "label": "approved" },
                { "label": "revise", "description": "Zakres wymaga poprawy.", "resume_comment_field": "comment" },
                { "label": "reject" }
            ],
            "resume_targets": { "revise": { "action_execution_id": "act-plan", "harness": "claude", "session_id": "s1" } },
            "episode": episode,
            "requested_at": "2026-10-09T11:54:00Z"
        })
    }

    fn question(prefilled: Option<&str>) -> Value {
        json!({
            "execution_id": "exec-1",
            "state_id": "review_scope",
            "action_execution_id": "act-7",
            "instruction": "Która wersja API?",
            "fields": [{ "name": "answer", "type": "text", "required": true }],
            "continuation": "resume_agent",
            "prefilled_answer": prefilled,
            "episode": "ep-q",
            "requested_at": "2026-10-09T11:54:00Z"
        })
    }

    fn approval(resumable: bool) -> Value {
        json!({
            "execution_id": "exec-1",
            "state_id": "review_scope",
            "action_execution_id": "act-7",
            "instruction": "Zatwierdź wynik",
            "outputs": [{ "label": "reviewed", "description": "Wynik przeglądu." }],
            "continuation": "approve_output",
            "approval": {
                "action_execution_id": "act-7",
                "result": { "output_label": "reviewed", "data": { "files": 3 }, "variables": {}, "exit_code": null, "stdout": "", "stderr": "" },
                "agent_session_id": if resumable { json!("sess-1") } else { Value::Null }
            },
            "episode": "ep-a",
            "requested_at": "2026-10-09T11:54:00Z"
        })
    }

    fn problem(proposed: bool) -> Value {
        json!({
            "execution_id": "exec-1",
            "state_id": "implement",
            "action_execution_id": "act-9",
            "instruction": "Krok nie dał etykiety",
            "outputs": [
                { "label": "implemented", "description": "Funkcja gotowa." },
                { "label": "needs_human_decision", "description": "Najpierw decyzja człowieka." }
            ],
            "continuation": "resolve_output",
            "problem": {
                "reason": "Odpowiedź agenta nie zawiera etykiety.",
                "answers": [{ "action_execution_id": "act-9", "reason": "brak etykiety", "answer_tail": "Done, all tests pass." }],
                "requirements": [
                    { "label": "implemented", "variables": ["summary"], "artifacts": [] },
                    { "label": "needs_human_decision", "variables": [], "artifacts": ["decision_doc"] }
                ],
                "analysis": if proposed { json!({
                    "label": "implemented",
                    "artifacts": {},
                    "variables": { "summary": "all units done", "files": 3 },
                    "rationale": "Odpowiedź mówi, że testy przechodzą."
                }) } else { Value::Null }
            },
            "episode": "ep-p",
            "requested_at": "2026-10-09T11:54:00Z"
        })
    }

    fn entry_limit() -> Value {
        json!({
            "execution_id": "exec-1",
            "state_id": "code_review",
            "action_execution_id": "act-limit",
            "instruction": "Krok osiągnął limit wejść.",
            "fields": [{
                "name": "entry_limit_decision",
                "type": "select",
                "options": ["continue", "reset_counter"],
                "required": false
            }],
            "outputs": [
                { "label": "clean", "description": "Brak ustaleń." },
                { "label": "findings", "description": "Są ustalenia." }
            ],
            "continuation": "entry_limit",
            "problem": {
                "reason": "entry limit reached (5/5)",
                "requirements": [
                    { "label": "clean", "variables": [] },
                    { "label": "findings", "variables": ["manual_note"] }
                ]
            },
            "entry_limit": { "entries": 5, "max_entries": 5 },
            "episode": "ep-limit",
            "requested_at": "2026-10-18T12:00:00Z"
        })
    }

    /// The gate, with the cursor on `revise`: the panel opens on the first entry.
    fn gate_app() -> TaskApp {
        let mut app = opened(with_pending(running("a", 1), gate("ep-1")));
        ch(&mut app, '2');
        app
    }

    // -- characterisation of the form semantics --------------------------------

    #[test]
    fn a_resume_comment_is_required_only_for_the_output_that_resumes_the_agent() {
        // 3f3dab2: `approved` has no need of the comment, `revise ↩` does.
        let mut app = opened(with_pending(running("a", 1), gate("ep-1")));
        // The state the agent returns to is known from the steps read.
        app.on_detail_read(
            "a",
            1,
            DetailRead::Timeline(Ok(timeline(
                "a",
                vec![position("plan", PositionStatus::Succeeded)],
                None,
            ))),
        );
        let items = chooser_of(&app).items();
        assert!(
            !items[0].fields[0].required,
            "approved: the comment is optional"
        );
        assert!(
            items[1].fields[0].required,
            "revise: the comment is required"
        );
        assert!(!items[2].fields[0].required);
        assert_eq!(
            items[1].resumes_agent.as_deref(),
            Some("plan"),
            "↩ returns to the agent: plan"
        );
        assert!(items[0].resumes_agent.is_none());

        // The panel opens on the first output, the one that does not resume.
        assert_eq!(selected_label(&app), "approved");
        ch(&mut app, '2');
        assert_eq!(selected_label(&app), "revise");
        // Enter without the comment takes the operator to the field, sends nothing.
        assert_eq!(press(&mut app, KeyCode::Enter), Request::None);
        assert_eq!(chooser_of(&app).focus(), ChooserFocus::Fields);
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Request::None,
            "still refused: the comment is empty"
        );
        assert!(chooser_of(&app).fields_of(1)[0].error().is_some());

        typed(&mut app, "Uwzględnij migrację");
        let delivery = delivery(press(&mut app, KeyCode::Enter));
        assert_eq!(delivery.chosen_label.as_deref(), Some("revise"));
        assert_eq!(delivery.values["comment"], "Uwzględnij migrację");
        assert_eq!(
            delivery.episode.as_deref(),
            Some("ep-1"),
            "the answer names its request"
        );
    }

    /// The `revise` gate of a workflow whose comment field is optional
    /// (KTD12): only the choice that resumes the agent needs it.
    fn optional_comment_gate() -> Value {
        json!({
            "execution_id": "exec-1",
            "state_id": "review_scope",
            "action_execution_id": "act-7",
            "instruction": "Przejrzyj pracę.",
            "fields": [{ "name": "comment", "type": "text", "required": false }],
            "outputs": [
                { "label": "approve" },
                { "label": "revise", "resume_comment_field": "comment" }
            ],
            "episode": "ep-r",
            "requested_at": "2026-10-09T11:54:00Z"
        })
    }

    #[test]
    fn revise_with_an_empty_optional_comment_is_refused_at_the_field() {
        let mut app = opened(with_pending(running("a", 1), optional_comment_gate()));
        ch(&mut app, '2');
        assert_eq!(selected_label(&app), "revise");
        assert!(chooser_of(&app).items()[1].fields[0].required);

        assert!(enter_until_error(&mut app), "the empty comment is refused");
        let field = &chooser_of(&app).fields_of(1)[0];
        assert_eq!(field.name, "comment");
        assert!(
            field.error().is_some_and(|error| error.contains("comment")),
            "{:?}",
            field.error()
        );
    }

    #[test]
    fn approve_with_an_empty_optional_comment_is_sent() {
        let mut app = opened(with_pending(running("a", 1), optional_comment_gate()));
        ch(&mut app, '1');
        assert_eq!(selected_label(&app), "approve");
        assert!(!chooser_of(&app).items()[0].fields[0].required);
        let delivery = delivery(enter_until_answer(&mut app));
        assert_eq!(delivery.chosen_label.as_deref(), Some("approve"));
        assert!(delivery.values.is_empty());
    }

    #[test]
    fn an_output_without_a_need_for_the_comment_is_sent_at_once() {
        let mut app = gate_app();
        ch(&mut app, '1');
        assert_eq!(selected_label(&app), "approved");
        assert_eq!(press(&mut app, KeyCode::Enter), Request::None);
        let request = sent(press(&mut app, KeyCode::Enter));
        assert_eq!(request.summary, "answered approved");
        let Submit::Input {
            pending_input_id,
            delivery,
        } = request.submit
        else {
            panic!("an input");
        };
        assert_eq!(pending_input_id, "ep-1");
        assert_eq!(delivery.chosen_label.as_deref(), Some("approved"));
        assert!(
            delivery.values.is_empty(),
            "a blank optional field is left out"
        );
    }

    #[test]
    fn a_select_that_offers_exactly_the_outputs_is_the_label_and_not_a_field() {
        // KTD17: the picked value is both the field and the chosen label.
        let form = json!({
            "execution_id": "exec-1",
            "state_id": "resolve_ambiguity",
            "action_execution_id": "act-1",
            "instruction": "Agent zatrzymał się na niejednoznaczności.",
            "fields": [
                { "name": "ambiguity_decision", "type": "select", "required": true, "options": ["answered", "replan"] },
                { "name": "ambiguity_answer", "type": "text" }
            ],
            "outputs": [{ "label": "answered" }, { "label": "replan" }],
            "episode": "ep-g",
            "requested_at": "2026-10-09T11:54:00Z"
        });
        let mut app = opened(with_pending(running("a", 1), form));
        let items = chooser_of(&app).items();
        assert_eq!(items.len(), 2, "one entry per output, no label row");
        assert!(items
            .iter()
            .all(|item| item.fields.len() == 1 && item.fields[0].name == "ambiguity_answer"));
        ch(&mut app, '2');
        assert_eq!(press(&mut app, KeyCode::Enter), Request::None);
        let delivery = delivery(press(&mut app, KeyCode::Enter));
        assert_eq!(delivery.chosen_label.as_deref(), Some("replan"));
        assert_eq!(delivery.values["ambiguity_decision"], "replan");
    }

    fn note(app: &TaskApp) -> String {
        app.notifier()
            .latest()
            .map(|note| note.text.clone())
            .unwrap_or_default()
    }

    #[test]
    fn a_rejected_resume_gives_the_reply_back_in_the_field() {
        // 2a9c6f2: the text of an answer that could not be delivered returns.
        let mut app = opened(with_pending(running("a", 1), question(Some("wersja 2"))));
        assert_eq!(composer_of(&app).fields_of(0)[0].value(), "wersja 2");
        assert_eq!(press(&mut app, KeyCode::Enter), Request::None);
        let delivery = delivery(press(&mut app, KeyCode::Enter));
        assert_eq!(delivery.values["answer"], "wersja 2");
        assert!(delivery.chosen_label.is_none(), "a question has no label");
    }

    #[test]
    fn a_question_is_answered_with_the_text_alone() {
        let mut app = opened(with_pending(running("a", 1), question(None)));
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Request::None,
            "the answer is required"
        );
        assert_eq!(composer_of(&app).focus(), ChooserFocus::Fields);
        typed(&mut app, "ab");
        app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
        typed(&mut app, "cd");
        press(&mut app, KeyCode::Left);
        press(&mut app, KeyCode::Left);
        typed(&mut app, "X");
        assert_eq!(
            composer_of(&app).fields_of(0)[0].value(),
            "ab\nXcd",
            "an editor, not an append-only line"
        );
        let delivery = delivery(press(&mut app, KeyCode::Enter));
        assert_eq!(
            delivery.values["answer"], "ab\nXcd",
            "typed text goes out unchanged"
        );
    }

    /// AE4: an empty comment is not sent, and the field says why.
    #[test]
    fn an_empty_comment_returning_the_work_to_the_agent_is_not_sent() {
        let mut app = opened(with_pending(running("a", 1), approval(true)));
        ch(&mut app, '2');
        assert_eq!(press(&mut app, KeyCode::Enter), Request::None);
        assert_eq!(press(&mut app, KeyCode::Enter), Request::None);
        let field = &chooser_of(&app).fields_of(1)[0];
        assert!(field.error().is_some(), "{:?}", field.error());
    }

    /// AE3: a wait without a session of the agent shows action 0 greyed with
    /// the reason of the server, and choosing it opens nothing.
    #[test]
    fn write_to_the_agent_is_greyed_with_the_reason_where_no_session_waits() {
        let failed = waiting_on(
            running("a", 1),
            AttentionKind::FailedStep,
            "fk1",
            Some("test"),
        );
        let mut app = opened(failed);
        let first = chooser_of(&app).items()[0].clone();
        assert_eq!(first.label, "Write to the agent");
        let reason = first.unavailable.expect("a reason");
        assert!(!reason.is_empty());
        ch(&mut app, '1');
        assert_eq!(press(&mut app, KeyCode::Enter), Request::None);
        assert_eq!(chooser_of(&app).focus(), ChooserFocus::Actions);
        assert!(note(&app).contains(&reason), "{}", note(&app));
    }

    /// A stopped task whose step failed: action 0 writes to the agent, with
    /// the server's words for what the message does.
    #[test]
    fn write_to_the_agent_is_offered_on_a_failed_step_with_the_servers_description() {
        let failed = waiting_on(
            with_runner(task("a", "stopped", 1), ExecutionStatus::Failed, "work"),
            AttentionKind::FailedStep,
            "fk1",
            Some("work"),
        );
        let offer = failed
            .actions
            .as_ref()
            .and_then(|actions| {
                actions.iter().find(|offer| {
                    offer.id == narsor_engine::controller_protocol::TaskActionId::Comment
                })
            })
            .cloned()
            .expect("the server offers the comment");
        let app = opened(failed);
        let first = chooser_of(&app).items()[0].clone();
        assert_eq!(first.label, "Write to the agent");
        assert_eq!(first.unavailable, None);
        assert_eq!(Some(first.description.clone()), offer.description);
        assert!(
            first.description.contains("new session"),
            "{}",
            first.description
        );
    }

    /// R8: a send that fails keeps the text in the field, and the panel says
    /// why.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_failed_message_to_the_agent_keeps_its_text() {
        let mut app = opened(with_pending(running("a", 1), approval(true)));
        ch(&mut app, '2');
        press(&mut app, KeyCode::Enter);
        typed(&mut app, "pierwsza\nlinia");
        let request = enter_until_answer(&mut app);
        app.perform(request).await;

        let waiting = app.detail().view("a").unwrap().waiting();
        assert!(waiting.error().is_some(), "the panel says why");
        assert_eq!(
            chooser_of(&app).fields_of(1)[0].value(),
            "pierwsza\nlinia",
            "the text stays in the field"
        );
        // The connection is down: the retry waits for it, the text stays.
        assert_eq!(press(&mut app, KeyCode::Enter), Request::None);
        assert_eq!(chooser_of(&app).fields_of(1)[0].value(), "pierwsza\nlinia");
    }

    #[test]
    fn lines_pasted_into_an_answer_stay_in_the_field_until_enter_sends_them() {
        let mut app = opened(with_pending(running("a", 1), question(None)));
        press(&mut app, KeyCode::Enter);
        assert_eq!(composer_of(&app).focus(), ChooserFocus::Fields);
        app.on_paste("wersja 2\r\nbez zmian\r\n");
        assert_eq!(
            composer_of(&app).fields_of(0)[0].value(),
            "wersja 2\nbez zmian\n"
        );
        assert!(app.panel_focused(), "the keys stay in the panel");
        assert!(app
            .detail()
            .draft("a")
            .is_some_and(|draft| draft.contains("wersja 2\nbez zmian")));
        let delivery = delivery(press(&mut app, KeyCode::Enter));
        assert_eq!(delivery.values["answer"], "wersja 2\nbez zmian\n");
    }

    #[test]
    fn a_paste_into_the_note_of_a_failed_step_is_sent_only_by_enter() {
        let failed = failed_step("a");
        let mut app = opened(failed);
        read_conductor(&mut app, conductor(true));
        ch(&mut app, '4');
        press(&mut app, KeyCode::Enter);
        app.on_paste("użyj\tnowszego toolchaina");
        assert_eq!(
            sent(press(&mut app, KeyCode::Enter)).submit,
            Submit::Operator(OperatorCommand::RestartStep {
                note: Some("użyj\tnowszego toolchaina".to_string()),
                failure_key: Some("fk1".to_string()),
            })
        );
    }

    #[test]
    fn a_paste_into_a_refused_answer_clears_the_refusal_as_typing_does() {
        let mut app = opened(with_pending(running("a", 1), problem(false)));
        ch(&mut app, '1');
        press(&mut app, KeyCode::Enter);
        // A multi-line field lets go on the second arrow in a row.
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        typed(&mut app, "bez znaku");
        assert!(enter_until_error(&mut app), "a key without '=' is refused");
        let error = |app: &TaskApp| {
            app.detail()
                .view("a")
                .unwrap()
                .waiting()
                .error()
                .map(str::to_string)
        };
        assert!(error(&app).is_some());

        app.on_paste("=1");
        assert_eq!(
            error(&app),
            None,
            "the refusal was about the text before the paste"
        );
    }

    #[test]
    fn a_paste_on_the_actions_of_the_panel_is_ignored() {
        let mut app = opened(with_pending(running("a", 1), gate("ep-1")));
        let before = selected_label(&app);
        app.on_paste("2\n");
        assert_eq!(selected_label(&app), before);
        assert_eq!(chooser_of(&app).focus(), ChooserFocus::Actions);
        assert!(chooser_of(&app)
            .items()
            .iter()
            .all(|item| item.fields.iter().all(|field| field.value().is_empty())));
        assert_eq!(app.detail().draft("a").unwrap_or_default(), "");
    }

    #[test]
    fn a_paste_on_the_task_list_runs_no_key_it_holds() {
        let mut app = app();
        app.load(listing(
            vec![
                titled(running("a", 1), "NAR-12"),
                titled(running("b", 2), "NAR-13"),
            ],
            "c",
        ));
        assert_eq!(app.focus(), Focus::List);
        let selected = app.list().selected_id().map(str::to_string);
        app.on_paste("j\nq\nq\n");
        assert_eq!(app.focus(), Focus::List, "no details opened");
        assert_eq!(app.list().selected_id(), selected.as_deref());
        assert!(!app.should_quit());
        ch(&mut app, 'q');
        assert!(
            !app.should_quit(),
            "the paste did not open the exit question"
        );
    }

    #[test]
    fn a_paste_leaves_the_exit_question_and_the_help_open() {
        let loaded = || {
            let mut loaded = app();
            loaded.load(listing(vec![titled(running("a", 1), "NAR-12")], "c"));
            loaded
        };
        let mut quitting = loaded();
        ch(&mut quitting, 'q');
        quitting.on_paste("q");
        assert!(!quitting.should_quit());
        ch(&mut quitting, 'q');
        assert!(quitting.should_quit(), "the exit question was still open");

        let mut helped = loaded();
        ch(&mut helped, '?');
        assert!(helped.is_help_open());
        helped.on_paste("tekst");
        assert!(helped.is_help_open());
    }

    #[test]
    fn a_paste_does_not_answer_a_confirmation_window() {
        let failed = waiting_on(
            task("a", "interrupted", 1),
            AttentionKind::ProvisioningFailed,
            "provisioning-1",
            None,
        );
        let mut app = opened(failed);
        ch(&mut app, '3');
        assert_eq!(press(&mut app, KeyCode::Enter), Request::None);
        assert!(app
            .overlay()
            .and_then(|overlay| overlay.confirmation())
            .is_some());
        app.on_paste("y\n");
        assert!(
            app.overlay()
                .and_then(|overlay| overlay.confirmation())
                .is_some(),
            "the window waits for its own y / n"
        );
        ch(&mut app, 'n');
        assert!(app.overlay().is_none());
    }

    #[test]
    fn an_answer_composer_keeps_its_draft_across_refresh_and_waiting_return() {
        let waiting = || with_pending(running("a", 1), question(None));
        let mut app = opened(waiting());
        press(&mut app, KeyCode::Enter);
        typed(&mut app, "pierwsza linia");
        app.on_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL));
        typed(&mut app, "druga linia");
        let answer = "pierwsza linia\ndruga linia";

        app.load(listing(vec![titled(waiting(), "NAR-12")], "refresh"));
        assert_eq!(composer_of(&app).fields_of(0)[0].value(), answer);

        app.load(listing(vec![titled(running("a", 1), "NAR-12")], "gone"));
        let panel = app.detail().view("a").unwrap().waiting();
        assert!(panel
            .released()
            .iter()
            .any(|draft| draft.text.contains(answer)));

        app.load(listing(vec![titled(waiting(), "NAR-12")], "return"));
        assert_eq!(composer_of(&app).fields_of(0)[0].value(), answer);
        let draft = app.detail().draft("a").expect("the answer draft");
        assert_eq!(draft.matches(answer).count(), 1, "{draft}");
    }

    #[test]
    fn an_approval_opens_on_accept_and_returns_to_the_agent_on_request() {
        // 9c6af7f / 4ca1e73: accepting is explicit, returning needs a comment.
        let mut app = opened(with_pending(running("a", 1), approval(true)));
        let labels: Vec<_> = chooser_of(&app)
            .items()
            .iter()
            .map(|item| item.label.clone())
            .collect();
        assert_eq!(labels, ["Accept", "Return to the agent"]);
        assert_eq!(
            selected_label(&app),
            "Accept",
            "the first entry is selected"
        );
        ch(&mut app, '2');
        assert_eq!(selected_label(&app), "Return to the agent");

        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Request::None,
            "the comment comes first"
        );
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Request::None,
            "and is required"
        );
        typed(&mut app, "popraw testy");
        let delivery = delivery(press(&mut app, KeyCode::Enter));
        assert_eq!(delivery.action, Some(HumanInputAction::Resume));
        assert_eq!(delivery.comment.as_deref(), Some("popraw testy"));

        let mut app = opened(with_pending(running("a", 1), approval(true)));
        ch(&mut app, '1');
        let request = sent(press(&mut app, KeyCode::Enter));
        assert_eq!(request.summary, "accepted reviewed");
        let Submit::Input { delivery, .. } = request.submit else {
            panic!("an input")
        };
        assert_eq!(delivery.action, Some(HumanInputAction::Approve));
        assert_eq!(delivery.episode.as_deref(), Some("ep-a"));
    }

    #[test]
    fn an_approval_whose_session_cannot_be_resumed_offers_a_new_one() {
        let app = opened(with_pending(running("a", 1), approval(false)));
        let item = &chooser_of(&app).items()[1];
        assert_eq!(item.label, "New session");
        assert!(item.description.contains("cannot be resumed"));
    }

    #[test]
    fn a_problem_keeps_the_reply_composer_separate_from_the_actions() {
        let mut app = opened(with_pending(running("a", 1), problem(false)));
        // The reply has no entry among the actions: Down from the last one
        // leads to the composer (Z3).
        let labels: Vec<_> = chooser_of(&app)
            .items()
            .iter()
            .map(|item| item.label.clone())
            .collect();
        assert!(
            !labels.iter().any(|label| label == "Write to the agent"),
            "{labels:?}"
        );
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        assert_eq!(composer_of(&app).focus(), ChooserFocus::Fields);
        typed(&mut app, "spróbuj jeszcze raz");
        press(&mut app, KeyCode::Tab);
        assert!(!app.panel_focused());
        assert!(app
            .detail()
            .view("a")
            .unwrap()
            .waiting()
            .draft_text()
            .contains("spróbuj jeszcze raz"));
        press(&mut app, KeyCode::BackTab);
        assert!(app.panel_focused());
        let delivery = delivery(press(&mut app, KeyCode::Enter));
        assert_eq!(
            delivery.agent_message.as_deref(),
            Some("spróbuj jeszcze raz")
        );
        assert!(delivery.chosen_label.is_none());
    }

    #[test]
    fn an_entry_limit_panel_shows_counts_and_offers_continue_reset_and_outputs() {
        let pending: narsor_protocol::api::PendingHumanInputView =
            serde_json::from_value(entry_limit()).expect("entry limit view");
        let panel = narsor::tui::input_form::InputPanel::from_definition(
            &narsor_protocol::panel::define(&pending, &|_| None),
            &|_| None,
        );
        assert_eq!(panel.kind(), narsor::tui::input_form::InputKind::EntryLimit);
        assert!(panel.context().iter().any(|line| line.text.contains("5/5")));
        let labels: Vec<_> = panel
            .items()
            .iter()
            .map(|item| item.label.as_str())
            .collect();
        assert_eq!(labels, ["clean", "findings", "Continue", "Reset counter"]);
        assert!(
            panel.items()[3].description.contains(
                "The limit stops guarding against a loop until the counter reaches 5 again."
            ),
            "{}",
            panel.items()[3].description
        );
        let continue_delivery = panel
            .delivery(&narsor::tui::chooser::Submission {
                index: 2,
                label: "Kontynuuj".to_string(),
                values: Vec::new(),
            })
            .unwrap();
        assert_eq!(continue_delivery.values["entry_limit_decision"], "continue");
        assert_eq!(continue_delivery.episode.as_deref(), Some("ep-limit"));
        let output_delivery = panel
            .delivery(&narsor::tui::chooser::Submission {
                index: 1,
                label: "findings".to_string(),
                values: vec![("variables.manual_note".to_string(), "triage".to_string())],
            })
            .unwrap();
        assert_eq!(output_delivery.chosen_label.as_deref(), Some("findings"));
        assert_eq!(output_delivery.variables["manual_note"], "triage");
    }

    #[test]
    fn a_problem_offers_the_conductors_label_and_values_marked_until_edited() {
        let mut app = opened(with_pending(running("a", 1), problem(true)));
        assert_eq!(
            selected_label(&app),
            "implemented",
            "the recommendation is selected"
        );
        let item = chooser_of(&app).selected_item().unwrap();
        assert!(item.recommended);
        let summary = &item.fields[0];
        assert_eq!(summary.name, "variables.summary");
        assert!(summary.is_proposed(), "◆ until the operator changes it");
        assert_eq!(summary.value(), "all units done");

        // Untouched, a proposal goes out as it was: the number stays a number.
        let delivery = delivery(enter_until_answer(&mut app));
        assert_eq!(delivery.chosen_label.as_deref(), Some("implemented"));
        assert_eq!(delivery.variables["summary"], "all units done");
        assert_eq!(delivery.variables["files"], json!(3));

        // Edited, the value is the operator's and the mark is gone.
        let mut app = opened(with_pending(running("a", 1), problem(true)));
        press(&mut app, KeyCode::Enter);
        typed(&mut app, "!");
        let field = &chooser_of(&app).selected_item().unwrap().fields[0];
        assert!(!field.is_proposed());
        assert_eq!(field.value(), "all units done!");
    }

    #[test]
    fn a_problem_label_needing_a_key_is_refused_until_it_is_given() {
        let mut app = opened(with_pending(running("a", 1), problem(false)));
        ch(&mut app, '2');
        assert_eq!(selected_label(&app), "needs_human_decision");
        assert!(
            enter_until_error(&mut app),
            "artifacts.decision_doc is required"
        );
        assert_eq!(chooser_of(&app).focus(), ChooserFocus::Fields);
        let field = &chooser_of(&app).fields_of(1)[0];
        assert_eq!(field.name, "artifacts.decision_doc");
        assert!(field
            .error()
            .is_some_and(|error| error.contains("artifacts.decision_doc")));

        // The required artifact, a field for more variables and the comment:
        // no field for artifacts the step does not require.
        let names: Vec<&str> = chooser_of(&app)
            .fields_of(1)
            .iter()
            .map(|field| field.name.as_str())
            .collect();
        assert_eq!(
            names,
            [
                "artifacts.decision_doc",
                "variables (klucz=wartość)",
                "komentarz"
            ]
        );

        typed(&mut app, "docs/decision.md");
        // A key of the operator's own, beside the ones the label needs.
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        typed(&mut app, "scope=account");
        let delivery = delivery(enter_until_answer(&mut app));
        assert_eq!(
            delivery.chosen_label.as_deref(),
            Some("needs_human_decision")
        );
        assert_eq!(delivery.artifacts["decision_doc"], "docs/decision.md");
        assert_eq!(delivery.variables["scope"], "account");
    }

    #[test]
    fn a_key_given_twice_or_without_a_value_is_refused_at_the_panel() {
        let mut app = opened(with_pending(running("a", 1), problem(false)));
        ch(&mut app, '1');
        press(&mut app, KeyCode::Enter);
        typed(&mut app, "x");
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        typed(&mut app, "summary=again");
        assert!(enter_until_error(&mut app), "duplicate keys are refused");
        let error = app
            .detail()
            .view("a")
            .unwrap()
            .waiting()
            .error()
            .expect("refused")
            .to_string();
        assert!(error.contains("variables.summary"), "{error}");

        // A line without `=` is refused too.
        let mut app = opened(with_pending(running("a", 1), problem(false)));
        ch(&mut app, '1');
        press(&mut app, KeyCode::Enter);
        // A multi-line field lets go on the second arrow in a row.
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        typed(&mut app, "bez znaku");
        assert!(enter_until_error(&mut app), "a key without '=' is refused");
        assert!(app.detail().view("a").unwrap().waiting().error().is_some());
    }

    #[test]
    fn the_conductors_summary_of_a_gate_recommends_an_output_with_the_diamond() {
        let pending: narsor_protocol::api::PendingHumanInputView =
            serde_json::from_value(gate("ep-1")).unwrap();
        let mut panel = narsor::tui::input_form::InputPanel::from_definition(
            &narsor_protocol::panel::define(&pending, &|_| None),
            &|_| None,
        );
        let annotation: narsor::api::AnnotationDto = serde_json::from_value(json!({
            "key": "ep-1", "summary": "brak planu migracji", "recommendation": "reject",
            "created_at": "2026-10-09T12:00:00Z"
        }))
        .unwrap();
        panel.annotate(&annotation);
        assert!(panel.items()[2].recommended);
        assert_eq!(panel.items()[2].label, "reject");
        assert!(panel
            .context()
            .iter()
            .any(|line| line.text.contains("◆ conductor: brak planu migracji")));

        // A summary of another request changes nothing.
        let mut other = narsor::tui::input_form::InputPanel::from_definition(
            &narsor_protocol::panel::define(&pending, &|_| None),
            &|_| None,
        );
        let mut stranger = annotation.clone();
        stranger.key = "ep-2".to_string();
        other.annotate(&stranger);
        assert!(other.items().iter().all(|item| !item.recommended));
    }

    #[test]
    fn permission_panel_offers_only_scoped_choices_for_resolvable_bash_denials() {
        let pending = |denials: serde_json::Value, session: Option<&str>| {
            serde_json::from_value::<narsor_protocol::api::PendingHumanInputView>(json!({
                "execution_id": "exec-1",
                "state_id": "implement",
                "action_execution_id": "act-8",
                "instruction": "Claude Code needs permission.",
                "fields": [],
                "continuation": "resolve_permission",
                "permission": {"denials": denials},
                "agent_harness": "claude-code",
                "agent_session_id": session,
                "episode": "ep-8",
                "requested_at": "2026-10-09T11:54:00Z"
            }))
            .unwrap()
        };
        let denial = |id: &str, command: &str, reason_type: &str| {
            json!({
                "tool_name": "Bash",
                "tool_use_id": id,
                "input": {"command": command},
                "cwd": "/tmp/task",
                "reason_type": reason_type,
                "reason": "This command requires approval."
            })
        };
        let labels = |panel: &narsor::tui::input_form::InputPanel| -> Vec<String> {
            panel
                .items()
                .iter()
                .map(|item| item.label.clone())
                .collect()
        };
        let decision = |panel: &narsor::tui::input_form::InputPanel, index: usize| {
            panel
                .delivery(&narsor::tui::chooser::Submission {
                    index,
                    label: panel.items()[index].label.clone(),
                    values: Vec::new(),
                })
                .unwrap()
        };

        // Compound commands are granted part by part, all denials at once,
        // and there is one refusal for all of them.
        let compound = pending(
            json!([
                denial("t1", "cargo build --release && echo OK", "asyncAgent"),
                denial("t2", "cargo test 2>&1 | sort", "asyncAgent"),
            ]),
            Some("session-8"),
        );
        let panel = narsor::tui::input_form::InputPanel::from_definition(
            &narsor_protocol::panel::define(&compound, &|_| None),
            &|_| None,
        );
        assert_eq!(
            labels(&panel),
            [
                "Deny all",
                "Allow exactly these commands",
                "Allow the group: Bash(cargo build *), Bash(echo OK *), Bash(cargo test *), Bash(sort)",
                "Allow by pattern…",
            ]
        );
        assert!(panel.items()[1]
            .description
            .contains("Bash(cargo build --release), Bash(echo OK), Bash(cargo test), Bash(sort)"));
        let delivery = decision(&panel, 1);
        let granted = delivery.permission_decision.unwrap();
        assert_eq!(granted.denial_index, None, "every denial");
        assert_eq!(
            granted.scope,
            Some(narsor_protocol::api::PermissionGrantScopeDto::ExactOperation)
        );
        assert_eq!(delivery.episode.as_deref(), Some("ep-8"));
        let refused = decision(&panel, 0).permission_decision.unwrap();
        assert_eq!(refused.denial_index, None);

        // A policy block is never granted; the grantable denial still is,
        // and the panel says why the other one is not.
        let mixed = pending(
            json!([
                denial("t1", "cargo test", "asyncAgent"),
                denial("t2", "rm -rf /", "rule"),
            ]),
            Some("session-8"),
        );
        let panel = narsor::tui::input_form::InputPanel::from_definition(
            &narsor_protocol::panel::define(&mixed, &|_| None),
            &|_| None,
        );
        assert_eq!(labels(&panel), ["Deny all", "Allow exactly: cargo test"]);
        assert_eq!(
            decision(&panel, 1)
                .permission_decision
                .unwrap()
                .denial_index,
            Some(0)
        );
        assert!(panel.context().iter().any(|line| line
            .text
            .contains("permission not available: Claude Code policy block")));

        // Without a session to resume, a grant could not reach the agent.
        let unresumable = pending(json!([denial("t1", "cargo test", "asyncAgent")]), None);
        let panel = narsor::tui::input_form::InputPanel::from_definition(
            &narsor_protocol::panel::define(&unresumable, &|_| None),
            &|_| None,
        );
        assert_eq!(labels(&panel), ["Deny"]);

        // A shell script no rule can pin down leaves only a refusal: it says
        // the agent will be asked for simple commands, and carries the
        // operator's message to the agent.
        let script = pending(
            json!([denial(
                "t1",
                "f=out.log; until grep -q done \"$f\"; do sleep 2; done",
                "asyncAgent"
            )]),
            Some("session-8"),
        );
        let panel = narsor::tui::input_form::InputPanel::from_definition(
            &narsor_protocol::panel::define(&script, &|_| None),
            &|_| None,
        );
        assert_eq!(labels(&panel), ["Deny", "Allow by pattern…"]);
        assert!(panel.items()[0].description.contains("simple commands"));
        let delivery = panel
            .delivery(&narsor::tui::chooser::Submission {
                index: 0,
                label: "Deny".to_string(),
                values: vec![(
                    narsor::tui::input_form::MESSAGE_FIELD.to_string(),
                    "  Uruchom cargo build --workspace --bins.  ".to_string(),
                )],
            })
            .unwrap();
        let refused = delivery.permission_decision.unwrap();
        assert_eq!(
            refused.decision,
            narsor_protocol::api::PermissionDecisionKindDto::Deny
        );
        assert_eq!(
            refused.message.as_deref(),
            Some("Uruchom cargo build --workspace --bins.")
        );
        assert_eq!(
            decision(&panel, 0).permission_decision.unwrap().message,
            None
        );

        // The operator's own pattern starts as the denied command and is
        // sent as typed; `*` allows every command, and a pattern no rule
        // can carry is refused before it is sent.
        let typed = &panel.items()[1];
        assert_eq!(typed.fields[0].name, narsor::tui::input_form::PATTERN_FIELD);
        assert!(typed.fields[0].required);
        assert!(typed.fields[0]
            .description
            .as_deref()
            .unwrap()
            .contains("EVERY"));
        let with_pattern = |pattern: &str| {
            panel.delivery(&narsor::tui::chooser::Submission {
                index: 1,
                label: typed.label.clone(),
                values: vec![(
                    narsor::tui::input_form::PATTERN_FIELD.to_string(),
                    pattern.to_string(),
                )],
            })
        };
        let granted = with_pattern(" * ").unwrap().permission_decision.unwrap();
        assert_eq!(
            granted.scope,
            Some(narsor_protocol::api::PermissionGrantScopeDto::Pattern)
        );
        assert_eq!(granted.pattern.as_deref(), Some("*"));
        assert!(with_pattern("echo (x)").is_err());
        assert!(with_pattern("  ").is_err());

        // A policy block is never lifted, so no pattern is offered for it.
        let blocked = pending(json!([denial("t1", "rm -rf /", "rule")]), Some("session-8"));
        let panel = narsor::tui::input_form::InputPanel::from_definition(
            &narsor_protocol::panel::define(&blocked, &|_| None),
            &|_| None,
        );
        assert_eq!(labels(&panel), ["Deny"]);
    }

    // -- the panel ------------------------------------------------------------

    /// A task whose agent step `test` failed while its runner waits, with
    /// the steps of its workflow, as the server offers it (#324).
    fn failed_step(id: &str) -> narsor_engine::controller_protocol::TaskSummary {
        let mut task = with_runner(
            with_controller(task(id, "running", 1)),
            ExecutionStatus::Failed,
            "test",
        );
        task.steps = Some(
            [("implement", StepKind::Agent), ("test", StepKind::Agent)]
                .into_iter()
                .map(|(step, kind)| StepView {
                    id: step.to_string(),
                    label: step.to_string(),
                    kind,
                })
                .collect(),
        );
        waiting_on(task, AttentionKind::FailedStep, "fk1", Some("test"))
    }

    /// #324: the panel of a failed step lists the `.` menu's actions with
    /// the same words, and Change step opens the menu on its steps.
    #[test]
    fn a_failed_step_panel_lists_the_actions_of_the_menu_with_its_words() {
        use narsor::tui::task_app::actions::Overlay;
        let mut app = opened(failed_step("a"));
        let panel: Vec<(String, String)> = chooser_of(&app)
            .items()
            .iter()
            .skip(1)
            .map(|item| (item.label.clone(), item.description.clone()))
            .collect();

        press(&mut app, KeyCode::Tab);
        ch(&mut app, '.');
        let menu = app.overlay().and_then(Overlay::actions).expect("the menu");
        let listed: Vec<(String, String)> = menu
            .form()
            .chooser()
            .items()
            .iter()
            .map(|item| (item.label.clone(), item.description.clone()))
            .collect();
        assert_eq!(panel, listed);
        for wanted in ["Stop", "Change step", "Start again", "Refresh environment"] {
            assert!(
                menu.labels().iter().any(|label| label == wanted),
                "{listed:?}"
            );
        }

        // Change step is a submenu: the panel hands it to the menu.
        let mut app = opened(failed_step("a"));
        ch(&mut app, '3');
        assert_eq!(selected_label(&app), "Change step");
        assert_eq!(press(&mut app, KeyCode::Enter), Request::None);
        let menu = app.overlay().and_then(Overlay::actions).expect("the menu");
        assert_eq!(menu.labels(), ["implement", "test"]);
    }

    #[test]
    fn a_failed_step_confirms_the_conductors_proposal() {
        let failed = failed_step("a");
        let mut app = opened(failed);
        read_conductor(&mut app, conductor(true));
        let labels: Vec<String> = chooser_of(&app)
            .items()
            .iter()
            .map(|item| item.label.clone())
            .collect();
        // Action 0, the server's offer, then the conductor's proposal.
        assert_eq!(
            labels[..6],
            [
                "Write to the agent",
                "Stop",
                "Change step",
                "Start again",
                "Refresh environment",
                "Clone"
            ],
            "{labels:?}"
        );
        assert!(labels[6].starts_with("Confirm: Uruchom krok"), "{labels:?}");
        assert!(labels[7].starts_with("Reject: Uruchom krok"));
        assert!(chooser_of(&app).items()[6].recommended, "◆ the conductor's");
        assert_eq!(
            chooser_of(&app).selected(),
            6,
            "the recommendation is selected"
        );

        let request = sent(press(&mut app, KeyCode::Enter));
        assert_eq!(
            request.submit,
            Submit::Operator(OperatorCommand::ConfirmProposal {
                proposal_id: "p1".to_string()
            })
        );
        assert_eq!(request.generation, 1);
        assert!(!request.key.is_empty());
    }

    #[test]
    fn an_optional_waiting_action_note_opens_with_enter() {
        let failed = failed_step("a");
        let mut app = opened(failed);
        read_conductor(&mut app, conductor(true));
        ch(&mut app, '4');

        assert_eq!(chooser_of(&app).selected(), 3);
        assert_eq!(press(&mut app, KeyCode::Enter), Request::None);
        assert_eq!(chooser_of(&app).focus(), ChooserFocus::Fields);
        typed(&mut app, "powód restartu");
        assert_eq!(chooser_of(&app).fields_of(3)[0].value(), "powód restartu");
        assert_eq!(
            sent(press(&mut app, KeyCode::Enter)).submit,
            Submit::Operator(OperatorCommand::RestartStep {
                note: Some("powód restartu".to_string()),
                failure_key: Some("fk1".to_string()),
            })
        );
    }

    #[test]
    fn a_failed_step_rejects_or_restarts_with_a_note_naming_its_failure() {
        let failed = failed_step("a");
        let mut app = opened(failed);
        read_conductor(&mut app, conductor(true));
        ch(&mut app, '8');
        assert_eq!(
            sent(press(&mut app, KeyCode::Enter)).submit,
            Submit::Operator(OperatorCommand::RejectProposal {
                proposal_id: "p1".to_string()
            })
        );

        ch(&mut app, '4');
        press(&mut app, KeyCode::Enter);
        typed(&mut app, "użyj nowszego toolchaina");
        assert_eq!(
            sent(press(&mut app, KeyCode::Enter)).submit,
            Submit::Operator(OperatorCommand::RestartStep {
                note: Some("użyj nowszego toolchaina".to_string()),
                failure_key: Some("fk1".to_string()),
            })
        );
    }

    #[test]
    fn a_failed_step_without_a_conductor_shows_the_raw_error_and_restarts() {
        let failed = failed_step("a");
        let mut app = opened(failed);
        let mut failing = position("test", PositionStatus::Failed);
        failing.error = Some("cargo test: exit 101".to_string());
        app.on_detail_read(
            "a",
            1,
            DetailRead::Timeline(Ok(timeline("a", vec![failing], None))),
        );
        read_conductor_response(
            &mut app,
            Ok(narsor::controller_protocol::ConductorReadResponse::Unavailable {
                reason:
                    narsor_engine::controller_protocol::ConversationUnavailableReason::RunnerUnreachable,
                message: "brak harnessu".to_string(),
            }),
        );
        let text = screen(&mut app, 120, 40);
        assert!(
            text.contains("conductor unavailable: brak harnessu"),
            "{text}"
        );
        // The raw error comes from the timeline once the entry is built again.
        assert_eq!(
            chooser_of(&app).items().len(),
            6,
            "action 0 and the server's offer"
        );
        let request = sent(enter_until_answer(&mut app));
        assert_eq!(
            request.submit,
            Submit::Operator(OperatorCommand::RestartStep {
                note: None,
                failure_key: Some("fk1".to_string())
            })
        );
    }

    #[test]
    fn a_proposal_from_the_chat_is_confirmed_or_rejected() {
        let waiting = waiting_on(
            running("a", 1),
            AttentionKind::ConductorProposal,
            "p1",
            Some("test"),
        );
        let mut app = opened(waiting);
        read_conductor(&mut app, conductor(false));
        let text = screen(&mut app, 120, 40);
        assert!(
            text.contains("conductor proposes: Uruchom krok od nowa"),
            "{text}"
        );
        assert_eq!(
            sent(press(&mut app, KeyCode::Enter)).submit,
            Submit::Operator(OperatorCommand::ConfirmProposal {
                proposal_id: "p1".to_string()
            })
        );
        ch(&mut app, '3');
        assert_eq!(
            sent(press(&mut app, KeyCode::Enter)).submit,
            Submit::Operator(OperatorCommand::RejectProposal {
                proposal_id: "p1".to_string()
            })
        );
    }

    #[test]
    fn a_failed_provisioning_starts_again_or_archives_after_the_confirmation_window() {
        let failed = waiting_on(
            task("a", "interrupted", 1),
            AttentionKind::ProvisioningFailed,
            "provisioning-1",
            None,
        );
        let mut app = opened(failed);
        assert_eq!(selected_label(&app), "Start again");
        assert_eq!(
            sent(press(&mut app, KeyCode::Enter)).submit,
            Submit::Owner(OwnerCommand::Start)
        );

        ch(&mut app, '3');
        assert!(chooser_of(&app).items()[2].irreversible);
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Request::None,
            "archiving asks first, in the shared window"
        );
        let confirmation = app
            .overlay()
            .and_then(|overlay| overlay.confirmation())
            .expect("the confirmation window");
        assert!(confirmation.heading().contains("Archive"));
        let text = screen(&mut app, 120, 40);
        assert!(
            text.contains("Deletes the workload and the storage")
                && text.contains("This cannot be undone"),
            "{text}"
        );
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Request::None,
            "Enter is not the answer to a y / n window"
        );
        assert!(app.overlay().is_some());
        ch(&mut app, 'n');
        assert!(app.overlay().is_none());
        assert!(
            app.panel_focused(),
            "n took the question back, it did not fold the panel"
        );
        assert_eq!(press(&mut app, KeyCode::Enter), Request::None, "asks again");
        assert_eq!(
            sent(ch(&mut app, 'y')).submit,
            Submit::Owner(OwnerCommand::Archive)
        );
    }

    #[test]
    fn two_waitings_are_named_and_page_down_steps_between_them() {
        let both = with_pending(with_pending(running("a", 1), gate("ep-1")), question(None));
        let mut app = opened(both);
        let waiting = |app: &TaskApp| app.detail().view("a").unwrap().waiting().current_index();
        assert_eq!(app.detail().view("a").unwrap().waiting().len(), 2);
        assert_eq!(waiting(&app), 0);
        let text = screen(&mut app, 120, 40);
        assert!(text.contains("Action  Answer"), "{text}");
        ch(&mut app, ']');
        assert_eq!(waiting(&app), 0, "the bracket keys do not step the forms");
        press(&mut app, KeyCode::PageDown);
        assert_eq!(waiting(&app), 1);
        press(&mut app, KeyCode::PageDown);
        assert_eq!(waiting(&app), 0, "the forms go round");
    }

    #[test]
    fn a_refresh_while_typing_keeps_the_draft_and_the_place() {
        let mut app = gate_app();
        press(&mut app, KeyCode::Enter);
        typed(&mut app, "Uwzględnij");
        assert!(app.detail().has_drafts());
        let waiting = with_pending(running("a", 1), gate("ep-1"));
        app.load(listing(vec![titled(waiting.clone(), "NAR-12")], "d"));
        app.on_stream(event(
            "e",
            "a",
            2,
            RunnerState::Running,
            TaskEventKind::Created,
        ));
        app.load(listing(vec![titled(waiting, "NAR-12")], "e"));
        assert!(app.panel_focused());
        assert_eq!(chooser_of(&app).focus(), ChooserFocus::Fields);
        assert_eq!(chooser_of(&app).fields_of(1)[0].value(), "Uwzględnij");
        assert!(app
            .detail()
            .draft("a")
            .is_some_and(|draft| draft.contains("Uwzględnij")));
        typed(&mut app, " migrację");
        assert_eq!(
            chooser_of(&app).fields_of(1)[0].value(),
            "Uwzględnij migrację"
        );
    }

    #[test]
    fn leaving_a_panel_of_one_form_folds_it_and_coming_back_brings_the_draft_back() {
        let mut app = gate_app();
        press(&mut app, KeyCode::Enter);
        typed(&mut app, "szkic");
        for leave in [KeyCode::Esc, KeyCode::Tab] {
            press(&mut app, leave);
            assert!(!app.panel_focused(), "{leave:?} leaves the panel");
            assert!(app.detail().view("a").unwrap().waiting().is_collapsed());
            assert!(app.detail().has_drafts(), "the draft stays");

            press(&mut app, KeyCode::Tab);
            assert!(app.panel_focused());
            assert_eq!(chooser_of(&app).fields_of(1)[0].value(), "szkic");
        }
    }

    #[test]
    fn a_waiting_that_goes_away_while_typing_folds_the_panel_and_keeps_the_draft() {
        let mut app = gate_app();
        press(&mut app, KeyCode::Enter);
        typed(&mut app, "moja odpowiedź");
        // Answered from the CLI: the row no longer waits.
        app.load(listing(vec![titled(running("a", 1), "NAR-12")], "d"));
        assert!(!app.panel_focused(), "the focus left the panel");
        let panel = app.detail().view("a").unwrap().waiting();
        assert!(panel.is_empty());
        assert_eq!(panel.released().len(), 1);
        assert!(panel.released()[0].text.contains("moja odpowiedź"));
        assert!(app.detail().has_drafts());
        let text = screen(&mut app, 120, 40);
        assert!(
            text.contains("moja odpowiedź") && text.contains("copy"),
            "{text}"
        );
        assert!(app
            .notifier()
            .latest()
            .unwrap()
            .text
            .contains("the wait is gone"));

        // `Esc` only folds; the draft stays.
        press(&mut app, KeyCode::Tab);
        assert!(app.panel_focused());
        assert!(screen(&mut app, 120, 40).contains("Shift+Delete deletes it"));
        press(&mut app, KeyCode::Esc);
        assert!(!app.panel_focused());
        assert!(app.detail().has_drafts());
        press(&mut app, KeyCode::Tab);
        assert!(app.panel_focused());

        // `Shift+Delete` dismisses the box on purpose.
        shift_delete(&mut app);
        assert!(!app.detail().has_drafts());
        assert!(!app.detail().view("a").unwrap().waiting().is_present());
        assert_eq!(app.notifier().latest().unwrap().text, "draft cleared");
    }

    #[test]
    fn shift_delete_clears_the_typed_field_of_a_waiting_and_the_draft_with_it() {
        let mut app = gate_app();
        press(&mut app, KeyCode::Enter);
        typed(&mut app, "moja odpowiedź");
        assert!(app.detail().has_drafts());
        shift_delete(&mut app);
        assert_eq!(chooser_of(&app).fields_of(1)[0].value(), "");
        assert!(!app.detail().has_drafts(), "a cleared field is no draft");
        assert_eq!(app.notifier().latest().unwrap().text, "draft cleared");
        typed(&mut app, "x");
        assert_eq!(chooser_of(&app).fields_of(1)[0].value(), "x", "keys stay");
    }

    /// R8: the waiting comes back under the same id — a task resumed after
    /// its runner was lost asks again — and the draft goes back to it: no
    /// copy is left behind and the focus is not taken.
    #[test]
    fn a_draft_goes_back_to_its_waiting_when_the_same_one_returns() {
        let mut app = gate_app();
        press(&mut app, KeyCode::Enter);
        typed(&mut app, "moja odpowiedź");
        app.load(listing(vec![titled(running("a", 1), "NAR-12")], "d"));
        assert_eq!(
            app.detail().view("a").unwrap().waiting().released().len(),
            1
        );
        assert!(!app.panel_focused());

        let back = with_pending(running("a", 1), gate("ep-1"));
        app.load(listing(vec![titled(back, "NAR-12")], "e"));
        let panel = app.detail().view("a").unwrap().waiting();
        assert!(panel.released().is_empty(), "{:?}", panel.released());
        assert_eq!(panel.len(), 1);
        assert_eq!(panel.current_waiting_id(), Some("ep-1"));
        assert_eq!(chooser_of(&app).fields_of(1)[0].value(), "moja odpowiedź");
        let draft = app.detail().draft("a").expect("the draft");
        assert_eq!(draft.matches("moja odpowiedź").count(), 1, "{draft}");
        assert!(!app.panel_focused(), "the focus stays where it was");
        assert_eq!(app.focus(), Focus::Details);
    }

    /// The draft of a waiting that returns among others goes back to its
    /// own entry, in the panel's order. The server's default form is shown
    /// (R14), and it is the one that returned.
    #[test]
    fn a_returning_waiting_takes_its_place_and_gets_its_draft_back() {
        let mut app = gate_app();
        press(&mut app, KeyCode::Enter);
        typed(&mut app, "pierwsza");
        app.load(listing(vec![titled(running("a", 1), "NAR-12")], "d"));
        let other = with_pending(running("a", 1), question(None));
        app.load(listing(vec![titled(other, "NAR-12")], "e"));
        assert_eq!(
            app.detail()
                .view("a")
                .unwrap()
                .waiting()
                .current_waiting_id(),
            Some("ep-q")
        );

        let both = with_pending(with_pending(running("a", 1), gate("ep-1")), question(None));
        app.load(listing(vec![titled(both, "NAR-12")], "f"));
        let panel = app.detail().view("a").unwrap().waiting();
        assert!(panel.released().is_empty());
        assert_eq!(panel.len(), 2);
        assert_eq!(panel.current_index(), 0, "the default form is shown");
        assert_eq!(panel.current_waiting_id(), Some("ep-1"));
        assert_eq!(chooser_of(&app).fields_of(1)[0].value(), "pierwsza");
        assert!(app
            .detail()
            .draft("a")
            .is_some_and(|draft| draft.matches("pierwsza").count() == 1));
    }

    /// Another waiting in its place does not take the draft: it stays to be
    /// copied.
    #[test]
    fn a_different_waiting_leaves_the_draft_where_it_was() {
        let mut app = gate_app();
        press(&mut app, KeyCode::Enter);
        typed(&mut app, "moja odpowiedź");
        app.load(listing(vec![titled(running("a", 1), "NAR-12")], "d"));
        let other = with_pending(running("a", 1), gate("ep-2"));
        app.load(listing(vec![titled(other, "NAR-12")], "e"));
        let panel = app.detail().view("a").unwrap().waiting();
        assert_eq!(panel.released().len(), 1);
        assert!(panel.released()[0].text.contains("moja odpowiedź"));
        assert_eq!(panel.current_waiting_id(), Some("ep-2"));
        assert_eq!(chooser_of(&app).draft_text(), "");
    }

    #[test]
    fn sending_without_a_connection_is_blocked_with_a_reason_and_keeps_the_draft() {
        let mut app = gate_app();
        press(&mut app, KeyCode::Enter);
        typed(&mut app, "tekst");
        app.on_stream(Some(Err(ClientError::Unavailable("down".to_string()))));
        assert_eq!(press(&mut app, KeyCode::Enter), Request::None);
        let note = app.notifier().latest().expect("a reason").clone();
        assert!(note.text.contains("blocked"), "{}", note.text);
        assert_eq!(note.severity, Severity::Warning);
        assert_eq!(chooser_of(&app).fields_of(1)[0].value(), "tekst");
    }

    #[test]
    fn quitting_always_requires_a_second_q_and_escape_cancels() {
        let mut app = gate_app();
        press(&mut app, KeyCode::Enter);
        typed(&mut app, "q?");
        assert_eq!(
            chooser_of(&app).fields_of(1)[0].value(),
            "q?",
            "q and ? are text while typing"
        );
        assert!(!app.should_quit());
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Esc);
        ch(&mut app, 'q');
        assert!(!app.should_quit(), "the first q opens confirmation");
        press(&mut app, KeyCode::Down);
        assert!(!app.should_quit(), "other keys leave the dialog open");
        press(&mut app, KeyCode::Esc);
        assert!(!app.should_quit(), "Esc cancels quitting");
        ch(&mut app, 'q');
        assert!(!app.should_quit(), "q must be pressed again");
        app.on_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL));
        assert!(!app.should_quit(), "modified q does not confirm quitting");
        ch(&mut app, 'q');
        assert!(app.should_quit());

        let mut app = gate_app();
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Char('?'));
        assert!(app.is_help_open());
        ch(&mut app, 'q');
        assert!(
            !app.should_quit(),
            "q from help opens the exit confirmation"
        );
        assert!(!app.is_help_open());
        press(&mut app, KeyCode::Esc);
        assert!(!app.should_quit());

        let mut app = gate_app();
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Esc);
        ch(&mut app, 'q');
        assert!(
            !app.should_quit(),
            "confirmation is required without a draft"
        );
        ch(&mut app, 'q');
        assert!(app.should_quit());
    }

    #[test]
    fn tab_in_the_details_goes_to_the_panel_and_a_task_that_waits_on_nothing_says_so() {
        let mut app = app();
        app.load(listing(vec![titled(running("a", 1), "NAR-12")], "c"));
        press(&mut app, KeyCode::Enter);
        assert!(!app.panel_focused());
        press(&mut app, KeyCode::Tab);
        assert!(!app.panel_focused());
        assert!(app
            .notifier()
            .latest()
            .unwrap()
            .text
            .contains("waits for nothing"));

        let mut app = gate_app();
        press(&mut app, KeyCode::Tab);
        assert!(!app.panel_focused() && app.focus() == Focus::Details);
        press(&mut app, KeyCode::Tab);
        assert!(app.panel_focused());
    }

    /// The timeline of `id` at `revision` with one running step,
    /// `review_scope`, whose conversation has two entries read.
    fn read_step_conversation(app: &mut TaskApp, id: &str, revision: u64) {
        use narsor::tui::task_app::tabs::conversation::AttemptRead;
        use narsor::tui::transcript::{TranscriptEntry, TranscriptEntryId};
        use narsor_engine::engine::ConversationState;
        let mut step = position("review_scope", PositionStatus::InProgress);
        step.conversation = ConversationState::Recorded;
        app.on_detail_read(
            id,
            revision,
            DetailRead::Timeline(Ok(timeline(id, vec![step], Some("review_scope #1")))),
        );
        let entries = ["1", "2"]
            .into_iter()
            .map(|entry| {
                TranscriptEntry::new(
                    TranscriptEntryId::from(entry),
                    vec![format!("line {entry}")],
                    Vec::new(),
                )
            })
            .collect();
        app.on_detail_read(
            id,
            revision,
            DetailRead::Attempt {
                attempt_id: "act-review_scope".to_string(),
                from: 0,
                result: Ok(AttemptRead {
                    entries,
                    next_entry: 2,
                    closed: false,
                    truncated_tail: false,
                    complete: true,
                    no_record: false,
                    source: narsor_engine::controller_protocol::ExecutionEventsSource::Runner,
                    recorded_at: None,
                }),
            },
        );
    }

    #[test]
    fn the_steps_conversation_keeps_its_focus_through_the_panel_and_the_menu() {
        use narsor::tui::keymap::Context;
        use narsor::tui::task_app::StepFocus;
        let mut app = gate_app();
        press(&mut app, KeyCode::Tab);
        assert!(!app.panel_focused() && app.focus() == Focus::Details);
        app.detail_mut()
            .set_tab(narsor::tui::task_app::DetailTab::Progress);
        read_step_conversation(&mut app, "a", 1);
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.step_focus(), StepFocus::Conversation);

        press(&mut app, KeyCode::Tab);
        assert!(app.panel_focused());
        assert_eq!(app.step_focus(), StepFocus::Conversation);
        press(&mut app, KeyCode::Tab);
        assert!(!app.panel_focused());
        assert_eq!(app.key_context().layer, Some(Context::StepConversation));

        ch(&mut app, '.');
        assert_eq!(app.key_context().base, Context::Menu);
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.key_context().layer, Some(Context::StepConversation));
        assert_eq!(app.step_focus(), StepFocus::Conversation);
    }

    #[test]
    fn untyped_keys_of_the_panel_are_the_keymaps() {
        let mut app = gate_app();
        assert_eq!(app.key_context().base, narsor::tui::keymap::Context::Panel);
        press(&mut app, KeyCode::Enter);
        assert_eq!(
            app.key_context().base,
            narsor::tui::keymap::Context::Form,
            "typing inherits no global key"
        );
        ch(&mut app, '?');
        assert!(!app.is_help_open());
        press(&mut app, KeyCode::Tab);
        ch(&mut app, '?');
        assert!(app.is_help_open());
    }

    fn conductor(with_failure: bool) -> ConductorView {
        let proposal = json!({
            "proposal_id": "p1",
            "text": "Uruchom krok od nowa",
            "at": "2026-10-09T12:00:00Z",
            "record": {
                "episode": if with_failure { "fk1" } else { "ep-x" },
                "state_id": "test",
                "proposal": { "kind": "retry", "summary": "Uruchom krok od nowa", "text": "z nowszym toolchainem" },
                "confidence": "high",
                "rationale": "Błąd wygląda na przejściowy."
            },
            "state": "pending"
        });
        let mut view = json!({ "available": true, "harness": "claude", "proposals": [proposal] });
        if with_failure {
            view["failure"] = json!({
                "key": "fk1",
                "episode": "fk1",
                "state_id": "test",
                "reason": "cargo test nie przeszło",
                "outcome": { "kind": "diagnosed", "diagnosis": "Testy padają przez toolchain.", "proposals": [] },
                "concluded_at": "2026-10-09T12:00:00Z"
            });
        }
        serde_json::from_value(view).expect("a conductor view")
    }

    fn read_conductor(app: &mut TaskApp, view: ConductorView) {
        read_conductor_response(
            app,
            Ok(ConductorReadResponse::Available {
                conductor: Box::new(view),
                source: ExecutionEventsSource::Runner,
            }),
        );
    }

    fn read_conductor_response(
        app: &mut TaskApp,
        result: Result<ConductorReadResponse, ClientError>,
    ) {
        app.on_detail_read("a", 1, DetailRead::Conductor(result));
    }

    // -- against a served control plane -----------------------------------------
}

/// U11: the action menu, the confirmations and the commands of the operator.
mod task_app_actions {

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    use narsor::api::{ApiClient, ClientError};
    use narsor::tui::keymap::{self, Action, Context};
    use narsor::tui::stepped::Stage;
    use narsor::tui::task_app::actions::{
        availability, environment_refresh_notice, movability, refusal_reason, verb, ActionPanel,
        ActionRequest, ActionSend, Availability, Overlay, PanelContent, TaskAction, NOTHING_TEXT,
        NOT_OFFERED, NO_DATA_TEXT, NO_OFFER,
    };
    use narsor::tui::task_app::notify::Severity;
    use narsor::tui::task_app::{Request, TaskApp};
    use narsor_engine::controller_protocol::{OperatorCommandView, TaskSummary};
    use narsor_engine::domain::ExecutionStatus;
    use narsor_engine::orchestration::{
        AttentionKind, OperatorCommand, OperatorCommandStatus, OwnerCommand, OwnerRef, RunnerState,
        TaskEventKind,
    };

    use super::task_app_support::{
        event, header_workspace, listing, offered, queued, task, titled, waiting_on,
        with_controller, with_header_workspaces, with_pr, with_runner, with_transitions,
    };

    fn offline_client() -> ApiClient {
        ApiClient::new("127.0.0.1:9".parse().unwrap(), "token")
    }

    fn app() -> TaskApp {
        TaskApp::new(offline_client(), "local", None)
    }

    /// One key. An `Enter` that asks for the confirmation of a send is
    /// answered with the `Enter` of the window, so a test that says "Enter
    /// sends" still reads so; the window itself is tested with `on_key`.
    fn press(app: &mut TaskApp, code: KeyCode) -> Request {
        let request = app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
        if code == KeyCode::Enter && request == Request::None && app.form_confirming() {
            return app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        }
        request
    }

    fn ch(app: &mut TaskApp, character: char) -> Request {
        press(app, KeyCode::Char(character))
    }

    /// The action panel, open over the screen.
    fn panel(app: &TaskApp) -> &ActionPanel {
        app.overlay()
            .and_then(Overlay::actions)
            .expect("the action panel")
    }

    /// The labels of the panel's level open now; none without a panel.
    fn panel_labels(app: &TaskApp) -> Vec<String> {
        app.overlay()
            .and_then(Overlay::actions)
            .map(ActionPanel::labels)
            .unwrap_or_default()
    }

    /// The step of the panel's form, while the panel is open.
    fn stage(app: &TaskApp) -> Option<Stage> {
        app.overlay()
            .and_then(Overlay::actions)
            .map(|panel| panel.form().stage())
    }

    /// The labels of the panel `task` opens.
    fn panel_of(task: TaskSummary) -> Vec<String> {
        let mut app = loaded(task);
        app.on_key(KeyEvent::new(KeyCode::Char('.'), KeyModifiers::NONE));
        panel_labels(&app)
    }

    /// Closes what is open over the screen, level by level.
    fn close_all(app: &mut TaskApp) {
        for _ in 0..5 {
            if app.overlay().is_none() {
                return;
            }
            press(app, KeyCode::Esc);
        }
    }

    /// The entry `label` of the panel's level open now: its digit, then
    /// `Enter`.
    fn pick(app: &mut TaskApp, label: &str) -> Request {
        let labels = panel_labels(app);
        let index = labels
            .iter()
            .position(|candidate| candidate == label)
            .unwrap_or_else(|| panic!("no entry {label} in {labels:?}"));
        ch(app, char::from(b'1' + u8::try_from(index).unwrap()));
        press(app, KeyCode::Enter)
    }

    /// `.` opens the panel and the entry `label` of its first level is
    /// chosen. A panel left open is closed first.
    fn open_entry(app: &mut TaskApp, label: &str) -> Request {
        close_all(app);
        let opened = app.on_key(KeyEvent::new(KeyCode::Char('.'), KeyModifiers::NONE));
        assert_eq!(opened, Request::None);
        pick(app, label)
    }

    /// An action of the panel without fields, the only way to it: chosen,
    /// then confirmed with the `Enter` of the confirmation step.
    fn choose(app: &mut TaskApp, label: &str) -> Request {
        let request = open_entry(app, label);
        if request == Request::None && stage(app) == Some(Stage::Confirm) {
            return press(app, KeyCode::Enter);
        }
        request
    }

    fn typed(app: &mut TaskApp, text: &str) {
        for character in text.chars() {
            ch(app, character);
        }
    }

    fn note(app: &TaskApp) -> String {
        app.notifier()
            .latest()
            .map(|note| note.text.clone())
            .unwrap_or_default()
    }

    /// A running task whose workspace `code` has a pull request.
    fn with_pull_request(task: TaskSummary) -> TaskSummary {
        with_header_workspaces(
            task,
            vec![with_pr(
                header_workspace("code", "orders-api", "feat/x"),
                "https://gitlab.example/g/api/-/merge_requests/42",
            )],
        )
    }

    fn running(id: &str, rank: u32) -> TaskSummary {
        with_runner(
            with_controller(task(id, "running", rank)),
            ExecutionStatus::Running,
            "review",
        )
    }

    fn finished(id: &str, rank: u32) -> TaskSummary {
        with_runner(
            with_controller(task(id, "running", rank)),
            ExecutionStatus::Completed,
            "done",
        )
    }

    fn runner_state(word: &str) -> TaskSummary {
        with_controller(task("a", word, 1))
    }

    /// A title for the row, and nothing else: the actions the test put on the
    /// task stay as they are.
    fn titled_as_served(mut task: TaskSummary) -> TaskSummary {
        task.title = Some("NAR-12".to_string());
        task
    }

    fn loaded(task: TaskSummary) -> TaskApp {
        let mut app = app();
        app.load(listing(vec![titled(task, "NAR-12")], "c"));
        app
    }

    fn act(request: Request) -> ActionRequest {
        match request {
            Request::Act(request) => *request,
            other => panic!("an action was expected, got {other:?}"),
        }
    }

    fn unavailable(task: &TaskSummary, action: TaskAction) -> String {
        match availability(task, action) {
            Availability::Unavailable(reason) => reason,
            Availability::Available => panic!("{action:?} should not be available"),
        }
    }

    fn available(task: &TaskSummary, action: TaskAction) -> bool {
        availability(task, action).is_available()
    }

    fn screen(app: &mut TaskApp, width: u16, height: u16) -> String {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| {
                narsor::tui::task_app::layout::render(
                    frame,
                    app,
                    &narsor::tui::style::Styles::new(false),
                    std::time::Instant::now(),
                )
            })
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        buffer
            .content()
            .chunks(usize::from(width))
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    // -- the table of origin §3 --------------------------------------------

    mod comment {
        use super::*;
        use crate::task_app_support::with_pending;
        use serde_json::{json, Value};

        fn stop_form(continuation: &str) -> Value {
            json!({
                "execution_id": "exec-1",
                "state_id": "review_scope",
                "action_execution_id": "act-7",
                "instruction": "Zatwierdź wynik",
                "outputs": [{ "label": "reviewed", "description": "Wynik przeglądu." }],
                "fields": [{ "name": "answer", "type": "text", "required": true }],
                "continuation": continuation,
                "approval": {
                    "action_execution_id": "act-7",
                    "result": { "output_label": "reviewed", "data": {}, "variables": {}, "exit_code": null, "stdout": "", "stderr": "" },
                    "agent_session_id": "sess-1"
                },
                "episode": "ep-1",
                "requested_at": "2026-10-09T11:54:00Z"
            })
        }

        /// What the server says a comment does at a stop the agent waits at.
        fn effect_at(continuation: &str) -> String {
            let task = with_pending(running("a", 1), stop_form(continuation));
            let offer = task
                .actions
                .as_ref()
                .and_then(|actions| {
                    actions.iter().find(|offer| {
                        offer.id == narsor_engine::controller_protocol::TaskActionId::Comment
                    })
                })
                .expect("a comment offer");
            assert!(offer.available);
            offer.effect.clone().expect("the effect")
        }

        #[test]
        fn a_paused_task_offers_a_comment_and_no_resume_in_the_panel() {
            let paused = runner_state("paused");
            assert!(available(&paused, TaskAction::Comment));
            let labels = panel_of(paused);
            assert!(
                labels
                    .iter()
                    .all(|label| !label.contains("Write")
                        && !label.to_lowercase().contains("resume")),
                "{labels:?}"
            );
            assert_eq!(verb(TaskAction::Comment), "comment");
        }

        #[test]
        fn a_running_task_is_not_offered_a_comment() {
            assert_eq!(
                unavailable(&running("a", 1), TaskAction::Comment),
                NOT_OFFERED
            );
        }

        #[test]
        fn the_words_of_a_comment_are_the_servers_for_each_stop() {
            assert!(effect_at("resume_agent").contains("in the same session"));
            assert!(effect_at("approve_output").contains("Does not approve"));
        }

        #[test]
        fn the_panel_has_no_comment_entry() {
            let mut app = loaded(runner_state("paused"));
            ch(&mut app, '.');
            let chooser = app.overlay().and_then(Overlay::chooser).expect("the panel");
            assert!(
                chooser
                    .items()
                    .iter()
                    .all(|item| !item.label.contains("write to the agent")),
                "the conversation writes, not the panel"
            );
        }
    }

    mod availability_table {
        use super::*;

        #[test]
        fn move_is_for_queued_tasks_only() {
            assert!(movability(&queued("a", 1)).is_available());
            for word in ["running", "paused", "interrupted", "provisioning"] {
                assert_eq!(
                    movability(&runner_state(word)).reason(),
                    Some("the task is not queued"),
                    "{word}"
                );
            }
        }

        fn offers(task: TaskSummary, label: &str) -> bool {
            panel_of(task).iter().any(|candidate| candidate == label)
        }

        #[test]
        fn pause_for_a_running_task_and_nothing_else() {
            assert!(offers(running("a", 1), "Pause"));
            // A stopped task is not paused again; it goes on by a comment,
            // a step chosen or a restart, never by a resume of the panel.
            for task in [
                runner_state("paused"),
                queued("a", 1),
                runner_state("provisioning"),
                runner_state("interrupted"),
                finished("a", 1),
                runner_state("pause_requested"),
            ] {
                let state = task.runner_state;
                assert!(!offers(task, "Pause"), "{state:?}");
            }
        }

        #[test]
        fn stop_needs_a_running_or_pausing_task_and_a_runner_that_answers() {
            assert!(offers(running("a", 1), "Stop"));
            for task in [
                queued("a", 1),
                runner_state("paused"),
                finished("a", 1),
                // No runner has reported yet.
                runner_state("running"),
            ] {
                let state = task.runner_state;
                assert!(!offers(task, "Stop"), "{state:?}");
            }
            let mut silent = running("a", 1);
            silent.runner.as_mut().unwrap().freshness =
                narsor_engine::controller_protocol::Freshness::Stale;
            assert!(!offers(offered(silent), "Stop"));
        }

        #[test]
        fn a_transition_needs_declared_exits() {
            let exits = [("approved", "ship", Some("Wypuszczamy."))];
            let transition = "Choose exit";
            assert!(offers(
                with_transitions(running("a", 1), "review", &exits, None),
                transition
            ));
            assert!(
                !offers(
                    with_transitions(running("a", 1), "review", &[], Some(&["plan"])),
                    transition
                ),
                "a forced jump alone is not an exit"
            );
            assert!(!offers(
                with_transitions(running("a", 1), "review", &[], None),
                transition
            ));
            assert!(!offers(running("a", 1), transition));
            assert!(!offers(queued("a", 1), transition));
        }

        #[test]
        fn start_again_is_for_interrupted_tasks_and_a_failed_provisioning() {
            let restart = "Start again";
            assert!(offers(runner_state("interrupted"), restart));
            assert!(offers(runner_state("unknown"), restart));
            let failed = waiting_on(
                runner_state("provisioning"),
                AttentionKind::ProvisioningFailed,
                "p-1",
                None,
            );
            assert!(offers(failed, restart));
            assert!(!offers(running("a", 1), restart));
            assert!(!offers(queued("a", 1), restart));
            assert!(!offers(runner_state("paused"), restart));
        }

        #[test]
        fn archive_is_offered_only_at_a_terminal_state_of_the_workflow() {
            let failed = waiting_on(
                runner_state("provisioning"),
                AttentionKind::ProvisioningFailed,
                "p-1",
                None,
            );
            // D80: the server offers archive once the run reached a terminal
            // state, or when no execution ever started (#118, #308); the
            // panel shows what it is given.
            for task in [
                finished("a", 1),
                runner_state("interrupted"),
                queued("a", 1),
            ] {
                let state = task.runner_state;
                assert!(offers(task, "Archive"), "{state:?}");
            }
            // A workload may be getting ready: not yet.
            assert!(!offers(failed, "Archive"), "provisioning");
            let stopped_mid_run =
                with_runner(runner_state("paused"), ExecutionStatus::Paused, "review");
            for task in [running("a", 1), stopped_mid_run] {
                let state = task.runner_state;
                assert!(!offers(task, "Archive"), "{state:?}");
            }
        }

        #[test]
        fn the_client_draws_the_offer_it_is_given_not_a_rule_of_its_own() {
            // The server leaves archive out; no local rule puts it back.
            let mut task = running("a", 1);
            task.actions.as_mut().unwrap().retain(|offer| {
                offer.id != narsor_engine::controller_protocol::TaskActionId::Archive
            });
            let mut app = app();
            app.load(listing(vec![titled_as_served(task)], "c"));
            ch(&mut app, '.');
            assert_eq!(panel_labels(&app), ["Pause", "Stop", "Clone"]);
        }

        #[test]
        fn a_task_without_an_offer_has_no_action_from_the_server() {
            // Covers AE6.
            let mut task = with_pull_request(running("a", 1));
            task.actions = None;
            assert_eq!(unavailable(&task, TaskAction::Comment), NO_OFFER);
            // Moving and opening a link are the client's own.
            assert_eq!(movability(&task).reason(), Some("the task is not queued"));
            let mut app = app();
            app.load(listing(vec![titled_as_served(task)], "c"));
            ch(&mut app, '.');
            assert_eq!(
                panel_labels(&app),
                ["Open the link"],
                "only the client's own link"
            );
            let mut task = running("a", 1);
            task.actions = None;
            let mut app = self::app();
            app.load(listing(vec![titled_as_served(task)], "c"));
            ch(&mut app, '.');
            assert_eq!(panel(&app).content(), PanelContent::NoData);
            assert!(panel_labels(&app).is_empty(), "no entry at all");
            let text = screen(&mut app, 120, 40);
            assert!(text.contains(NO_DATA_TEXT), "{text}");
        }

        #[test]
        fn an_older_server_that_describes_nothing_gives_the_panel_no_data() {
            let mut task = running("a", 1);
            for offer in task.actions.as_mut().unwrap() {
                offer.label = None;
                offer.description = None;
            }
            let mut app = app();
            app.load(listing(vec![titled_as_served(task)], "c"));
            ch(&mut app, '.');
            assert_eq!(panel(&app).content(), PanelContent::NoData);
        }

        #[test]
        fn an_empty_offer_says_nothing_can_be_done() {
            let mut task = running("a", 1);
            task.actions = Some(Vec::new());
            let mut app = app();
            app.load(listing(vec![titled_as_served(task.clone())], "c"));
            ch(&mut app, '.');
            assert_eq!(panel(&app).content(), PanelContent::Nothing);
            let text = screen(&mut app, 120, 40);
            assert!(text.contains(NOTHING_TEXT), "{text}");
            assert_eq!(unavailable(&task, TaskAction::Comment), NOT_OFFERED);
            // No form, so the frame title has no step indicator. The check is
            // on the frame row: the task header can say `step`.
            let frame_row = text
                .lines()
                .find(|row| row.contains('╭') && row.contains("Actions"))
                .unwrap_or_else(|| panic!("no panel frame row:\n{text}"));
            assert!(!frame_row.contains("step"), "{text}");
        }

        #[test]
        fn the_panel_takes_no_rows_for_a_heading() {
            // Covers AE3: the same panel was 2 rows higher with the heading.
            let mut app = loaded(running("a", 1));
            ch(&mut app, '.');
            assert_eq!(
                narsor::tui::task_app::actions::panel_height(panel(&app), 100),
                9
            );
        }

        #[test]
        fn a_link_needs_a_pull_request_address() {
            assert_eq!(
                unavailable(&running("a", 1), TaskAction::OpenLink),
                "the task has no PR link yet"
            );
            let without_pr = with_header_workspaces(
                running("a", 1),
                vec![header_workspace("code", "orders-api", "main")],
            );
            assert_eq!(
                unavailable(&without_pr, TaskAction::OpenLink),
                "the task has no PR link yet"
            );
            let unsafe_scheme = with_header_workspaces(
                running("a", 1),
                vec![with_pr(
                    header_workspace("code", "orders-api", "main"),
                    "javascript:alert(1)",
                )],
            );
            assert!(!available(&unsafe_scheme, TaskAction::OpenLink));
            assert!(available(
                &with_pull_request(running("a", 1)),
                TaskAction::OpenLink
            ));
            assert!(!TaskAction::OpenLink.changes_state());
        }

        #[test]
        fn the_link_is_the_last_entry_of_the_panel() {
            assert_eq!(
                panel_of(with_pull_request(running("a", 1))),
                ["Pause", "Stop", "Clone", "Open the link"]
            );
        }
    }

    // -- the panel ----------------------------------------------------------

    mod menu {
        use super::*;
        use narsor_protocol::controller::{TaskActionId, TaskActionOffer, TaskActionSend};

        #[test]
        fn dot_on_a_running_task_lists_only_what_can_be_done() {
            // Covers AE1.
            let mut app = loaded(running("a", 1));
            ch(&mut app, '.');
            assert_eq!(panel_labels(&app), ["Pause", "Stop", "Clone"]);
            let chooser = app.overlay().unwrap().chooser().unwrap();
            assert!(
                chooser
                    .items()
                    .iter()
                    .all(|item| item.unavailable.is_none()),
                "nothing greyed out"
            );
            assert!(chooser.items()[1].irreversible, "stop cannot be undone");
            assert!(chooser.items()[0].description.contains("finishes its step"));
            assert_eq!(app.key_context().base, Context::Menu);
        }

        #[test]
        fn a_stopped_task_refreshes_its_environment_at_the_generation_the_operator_saw() {
            let mut stopped = runner_state("stopped");
            stopped.generation = 4;
            let mut app = loaded(stopped);
            let request = act(choose(&mut app, "Refresh environment"));
            assert_eq!(request.send, ActionSend::RefreshEnvironment);
            assert_eq!(request.generation, 4);
            assert!(
                !panel_of(running("a", 1)).contains(&"Refresh environment".to_string()),
                "a running task is paused first"
            );
        }

        #[test]
        fn the_bar_says_the_environment_refresh_is_requested() {
            use narsor_protocol::controller::EnvironmentRefreshResult;
            let text =
                environment_refresh_notice(&EnvironmentRefreshResult::Requested { generation: 2 });
            assert!(text.starts_with("environment refresh requested"), "{text}");
        }

        #[test]
        fn the_transition_entry_is_there_when_the_state_has_exits() {
            let task = with_transitions(
                running("a", 1),
                "review",
                &[("approved", "ship", None)],
                None,
            );
            assert!(panel_of(task).contains(&"Choose exit".to_string()));
        }

        #[test]
        fn the_menu_moves_picks_by_digit_and_closes_with_esc() {
            let mut app = loaded(with_pull_request(running("a", 1)));
            ch(&mut app, '.');
            assert_eq!(app.overlay().unwrap().chooser().unwrap().selected(), 0);
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Down);
            assert_eq!(app.overlay().unwrap().chooser().unwrap().selected(), 2);
            press(&mut app, KeyCode::Up);
            assert_eq!(app.overlay().unwrap().chooser().unwrap().selected(), 1);
            ch(&mut app, '3');
            assert_eq!(app.overlay().unwrap().chooser().unwrap().selected(), 2);
            press(&mut app, KeyCode::Esc);
            assert!(app.overlay().is_none());
            assert_eq!(app.key_context().base, Context::List);
        }

        #[test]
        fn every_action_waits_for_the_enter_of_its_confirmation() {
            // Covers AE4.
            let mut app = loaded(running("a", 1));
            assert_eq!(open_entry(&mut app, "Pause"), Request::None);
            assert_eq!(stage(&app), Some(Stage::Confirm));
            assert_eq!(panel(&app).form().step_text(), "step 2 of 2");
            assert_eq!(app.key_context().base, Context::FormConfirm);
            let text = screen(&mut app, 120, 40);
            assert!(text.contains("finishes its step"), "the effect: {text}");

            assert_eq!(press(&mut app, KeyCode::Esc), Request::None);
            assert_eq!(stage(&app), Some(Stage::Choice), "nothing was sent");

            let request = act(press(&mut app, KeyCode::Enter).or_confirm(&mut app));
            assert_eq!(request.send, ActionSend::Owner(OwnerCommand::Pause));
            assert!(app.overlay().is_none());
        }

        #[test]
        fn an_action_the_client_does_not_know_is_drawn_confirmed_and_sent() {
            // Covers AE8.
            let mut task = running("a", 1);
            let mut unknown = TaskActionOffer::described(
                TaskActionId::Unrecognized,
                "Interrupt step",
                "Przerywa krok; wykonanie da się odtworzyć.",
            );
            // Between the pause (60) and the stop (70) of the server.
            unknown.order = 65;
            unknown.send = Some(TaskActionSend::operator(&OperatorCommand::Interrupt));
            task.actions.as_mut().unwrap().push(unknown);
            let mut app = app();
            app.load(listing(vec![titled_as_served(task)], "c"));
            ch(&mut app, '.');
            assert_eq!(
                panel_labels(&app),
                ["Pause", "Interrupt step", "Stop", "Clone"],
                "in the server's order"
            );
            let request = act(choose(&mut app, "Interrupt step"));
            assert_eq!(
                request.send,
                ActionSend::Operator(OperatorCommand::Interrupt)
            );
            assert_eq!(request.summary, "\"Interrupt step\" sent to the runner");
        }

        #[test]
        fn an_action_whose_command_the_client_cannot_read_is_not_sent() {
            let mut task = running("a", 1);
            let mut unknown =
                TaskActionOffer::described(TaskActionId::Unrecognized, "Teleport", "Nowe.");
            unknown.send = Some(TaskActionSend::Unrecognized);
            unknown.order = 100;
            task.actions.as_mut().unwrap().push(unknown);
            let mut app = app();
            app.load(listing(vec![titled_as_served(task)], "c"));
            assert_eq!(choose(&mut app, "Teleport"), Request::None);
            assert!(note(&app).contains("newer version"), "{}", note(&app));
        }

        #[test]
        fn the_move_keys_work_from_the_menu_of_a_queued_task() {
            let mut app = app();
            app.load(listing(vec![queued("a", 1), queued("b", 2)], "c"));
            ch(&mut app, '.');
            let ctrl_down = app.on_key(KeyEvent::new(KeyCode::Down, KeyModifiers::CONTROL));
            assert_eq!(ctrl_down, Request::None, "Ctrl+↓ is no longer a move");
            let request = ch(&mut app, '-');
            assert!(matches!(request, Request::Move(_)), "{request:?}");
            assert!(app.overlay().is_none(), "a move to make closes the menu");
        }

        #[test]
        fn the_menu_is_rebuilt_when_the_task_changes_and_closed_when_it_leaves() {
            let mut app = loaded(running("a", 1));
            ch(&mut app, '.');
            app.load(listing(vec![titled(runner_state("paused"), "NAR-12")], "d"));
            assert!(
                !panel_labels(&app).contains(&"Pause".to_string()),
                "the task stopped: it cannot be paused again"
            );
            app.on_stream(event(
                "e",
                "a",
                3,
                RunnerState::Archived,
                TaskEventKind::Created,
            ));
            assert!(app.overlay().is_none(), "the task left the list");
        }

        #[test]
        fn the_menu_opens_from_the_details_too() {
            let mut app = loaded(running("a", 1));
            press(&mut app, KeyCode::Enter);
            ch(&mut app, '.');
            assert!(app.overlay().is_some());
        }

        #[test]
        fn nothing_is_opened_without_a_task() {
            let mut app = app();
            ch(&mut app, '.');
            assert!(app.overlay().is_none());
        }

        /// The row of the first line that holds `needle`.
        fn row_of(text: &str, needle: &str) -> usize {
            text.lines()
                .position(|line| line.contains(needle))
                .unwrap_or_else(|| panic!("no {needle} in:\n{text}"))
        }

        #[test]
        fn the_panel_takes_the_place_of_the_conversation_form() {
            let mut app = loaded(running("a", 1));
            press(&mut app, KeyCode::Enter);
            ch(&mut app, '.');
            let text = screen(&mut app, 140, 40);
            let tabs = row_of(&text, "Progress");
            let heading = row_of(&text, "step 1 of 2");
            assert!(heading > tabs, "under the tabs of the details:\n{text}");
            assert!(text.contains("Pause"), "{text}");
            assert_eq!(app.focus(), narsor::tui::task_app::Focus::Details);
            press(&mut app, KeyCode::Esc);
            assert!(app.overlay().is_none());
            assert_eq!(
                app.focus(),
                narsor::tui::task_app::Focus::Details,
                "the focus is where it was"
            );
        }

        #[test]
        fn the_panel_fits_a_small_terminal() {
            let mut app = loaded(with_pull_request(running("a", 1)));
            ch(&mut app, '.');
            let text = screen(&mut app, 80, 24);
            assert!(text.contains("Pause"), "{text}");
            let last = text.lines().last().unwrap_or_default();
            assert_eq!(last.trim(), "? help", "the bar stays: {text}");
        }
    }

    /// `Enter` that answers the confirmation step when the panel asks for it.
    trait OrConfirm {
        fn or_confirm(self, app: &mut TaskApp) -> Request;
    }

    impl OrConfirm for Request {
        fn or_confirm(self, app: &mut TaskApp) -> Request {
            if self == Request::None && stage(app) == Some(Stage::Confirm) {
                press(app, KeyCode::Enter)
            } else {
                self
            }
        }
    }

    // -- the actions -------------------------------------------------------

    mod shortcuts {
        use super::*;

        #[test]
        fn a_queued_task_has_no_pause_to_choose() {
            assert!(!panel_of(queued("a", 1)).contains(&"Pause".to_string()));
        }

        #[test]
        fn pause_of_a_running_task_goes_after_its_confirmation() {
            let mut app = loaded(running("a", 1));
            let pause = act(choose(&mut app, "Pause"));
            assert_eq!(pause.send, ActionSend::Owner(OwnerCommand::Pause));
            assert_eq!(pause.generation, 1);
            assert_eq!(pause.verb, "pause");
            assert_eq!(pause.summary, "\"Pause\" ordered");
            assert!(!pause.key.is_empty());
            assert!(app.overlay().is_none());
        }

        #[test]
        fn a_stopped_task_starts_a_script_step_again_through_the_runner() {
            let mut task = with_runner(runner_state("paused"), ExecutionStatus::Paused, "build");
            task.runner
                .as_mut()
                .unwrap()
                .execution_cursor
                .current_action_type = Some("script".to_string());
            let mut app = loaded(offered(task));
            let restart = act(choose(&mut app, "Start again"));
            assert_eq!(
                restart.send,
                ActionSend::Operator(OperatorCommand::RestartStep {
                    note: None,
                    failure_key: None
                })
            );
        }

        #[test]
        fn freeing_a_slot_sends_the_pause_before_its_time() {
            let mut task = running("a", 1);
            task.slot_release_pending = true;
            let mut app = loaded(offered(task));
            let release = act(choose(&mut app, "Release slot"));
            assert_eq!(release.send, ActionSend::Owner(OwnerCommand::ReleaseSlot));
            assert_eq!(release.summary, "\"Release slot\" ordered");
        }

        #[test]
        fn an_interrupted_task_starts_again_and_a_running_one_has_no_restart() {
            let mut app = loaded(runner_state("interrupted"));
            let start = act(choose(&mut app, "Start again"));
            assert_eq!(start.send, ActionSend::Owner(OwnerCommand::Start));
            assert!(!panel_of(running("a", 1)).contains(&"Start again".to_string()));
        }

        #[test]
        fn the_panel_works_in_the_details_too() {
            let mut app = loaded(running("a", 1));
            press(&mut app, KeyCode::Enter);
            let pause = act(choose(&mut app, "Pause"));
            assert_eq!(pause.send, ActionSend::Owner(OwnerCommand::Pause));
        }

        #[test]
        fn the_focus_comes_back_where_it_was_after_an_action() {
            // R13.
            use narsor::tui::task_app::Focus;
            for (open_details, focus) in [(false, Focus::List), (true, Focus::Details)] {
                let mut app = loaded(running("a", 1));
                if open_details {
                    press(&mut app, KeyCode::Enter);
                }
                assert_eq!(app.focus(), focus);
                let pause = act(choose(&mut app, "Pause"));
                assert_eq!(pause.send, ActionSend::Owner(OwnerCommand::Pause));
                assert!(app.overlay().is_none());
                assert_eq!(app.focus(), focus, "the focus is where it was");
            }
        }

        #[test]
        fn a_retry_of_a_decision_that_got_no_answer_reuses_its_key() {
            let mut app = loaded(running("a", 1));
            let first = act(choose(&mut app, "Pause"));
            let again = act(choose(&mut app, "Pause"));
            assert_eq!(first.key, again.key, "the same decision, the same key");
        }

        #[tokio::test]
        async fn a_lost_connection_keeps_the_key_for_the_retry() {
            let mut app = loaded(running("a", 1));
            let first = act(choose(&mut app, "Pause"));
            app.perform(Request::Act(Box::new(first.clone()))).await;
            assert!(
                app.notifier().latest().unwrap().severity == Severity::Error,
                "{}",
                note(&app)
            );
            // The connection came back.
            app.load(listing(vec![titled(running("a", 1), "NAR-12")], "d"));
            let again = act(choose(&mut app, "Pause"));
            assert_eq!(first.key, again.key);
        }
    }

    // -- the confirmation step ---------------------------------------------

    mod confirmation {
        use super::*;

        #[test]
        fn stop_shows_its_effect_and_risk_and_enter_sends_the_stop() {
            let mut app = loaded(running("a", 1));
            assert_eq!(open_entry(&mut app, "Stop"), Request::None);
            assert_eq!(stage(&app), Some(Stage::Confirm));
            let chosen = panel(&app).form().chosen().expect("the chosen action");
            assert!(chosen.irreversible);
            assert!(
                chosen.description.contains("\"review\""),
                "the step it cuts short: {}",
                chosen.description
            );
            assert!(chosen.description.contains("The agent session stays"));
            assert_eq!(app.key_context().base, Context::FormConfirm);
            let text = screen(&mut app, 120, 40);
            assert!(text.contains("! irreversible"), "{text}");

            let request = act(press(&mut app, KeyCode::Enter));
            assert_eq!(
                request.send,
                ActionSend::Operator(OperatorCommand::StopStep)
            );
            assert_eq!(request.task_id, "a");
            assert_eq!(request.generation, 1);
            assert!(!request.key.is_empty());
            assert!(app.overlay().is_none());
            assert_eq!(app.key_context().base, Context::List);
        }

        #[test]
        fn esc_takes_it_back_and_other_keys_do_nothing() {
            let mut app = loaded(running("a", 1));
            open_entry(&mut app, "Stop");
            assert_eq!(ch(&mut app, 'j'), Request::None);
            assert_eq!(ch(&mut app, 'y'), Request::None);
            assert_eq!(
                app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT)),
                Request::None
            );
            assert_eq!(stage(&app), Some(Stage::Confirm), "only Enter and Esc");
            assert_eq!(press(&mut app, KeyCode::Esc), Request::None);
            assert_eq!(stage(&app), Some(Stage::Choice));
            assert_eq!(press(&mut app, KeyCode::Esc), Request::None);
            assert!(app.overlay().is_none());
        }

        #[test]
        fn archive_says_it_cannot_be_undone_and_enter_archives() {
            let mut app = loaded(finished("a", 1));
            open_entry(&mut app, "Archive");
            let chosen = panel(&app).form().chosen().expect("the chosen action");
            assert!(chosen
                .description
                .contains("Deletes the workload and the storage"));
            assert!(chosen.description.contains("cannot undo"));
            let request = act(press(&mut app, KeyCode::Enter));
            assert_eq!(request.send, ActionSend::Owner(OwnerCommand::Archive));
        }

        #[test]
        fn a_refresh_during_the_confirmation_keeps_the_generation_the_operator_saw() {
            let mut app = loaded(finished("a", 1));
            open_entry(&mut app, "Archive");
            assert_eq!(stage(&app), Some(Stage::Confirm));

            let mut changed = finished("a", 1);
            changed.generation = 2;
            app.load(listing(vec![titled(changed, "NAR-12")], "d"));
            assert_eq!(stage(&app), Some(Stage::Confirm), "the panel stays");

            let request = act(press(&mut app, KeyCode::Enter));
            assert_eq!(request.send, ActionSend::Owner(OwnerCommand::Archive));
            assert_eq!(
                request.generation, 1,
                "the server refuses a task that changed since"
            );
        }

        #[test]
        fn a_refresh_before_the_choice_takes_the_new_generation() {
            let mut app = loaded(finished("a", 1));
            ch(&mut app, '.');
            let mut changed = finished("a", 1);
            changed.generation = 2;
            app.load(listing(vec![titled(changed, "NAR-12")], "d"));

            let request = act(pick(&mut app, "Archive").or_confirm(&mut app));
            assert_eq!(request.generation, 2);
        }

        #[test]
        fn a_new_choice_after_esc_takes_the_generation_of_the_last_refresh() {
            let mut app = loaded(finished("a", 1));
            open_entry(&mut app, "Archive");
            assert_eq!(stage(&app), Some(Stage::Confirm));

            let mut changed = finished("a", 1);
            changed.generation = 2;
            app.load(listing(vec![titled(changed, "NAR-12")], "d"));
            assert_eq!(press(&mut app, KeyCode::Esc), Request::None);
            assert_eq!(stage(&app), Some(Stage::Choice));

            let request = act(pick(&mut app, "Archive").or_confirm(&mut app));
            assert_eq!(request.send, ActionSend::Owner(OwnerCommand::Archive));
            assert_eq!(
                request.generation, 2,
                "the operator chose again on the offer of generation 2"
            );
        }

        #[test]
        fn every_action_asks_the_same_way() {
            for (label, task) in [
                ("Pause", running("a", 1)),
                ("Stop", running("a", 1)),
                ("Archive", finished("a", 1)),
                ("Start again", runner_state("interrupted")),
            ] {
                let mut app = loaded(task);
                open_entry(&mut app, label);
                assert_eq!(stage(&app), Some(Stage::Confirm), "{label}");
                assert_eq!(app.key_context().base, Context::FormConfirm, "{label}");
            }
        }

        #[test]
        fn enter_does_not_send_without_a_connection() {
            let mut app = loaded(running("a", 1));
            open_entry(&mut app, "Stop");
            app.on_stream(Some(Err(ClientError::Unavailable("down".into()))));
            assert_eq!(press(&mut app, KeyCode::Enter), Request::None);
            assert!(note(&app).contains("blocked"), "{}", note(&app));
        }

        #[test]
        fn the_panel_closes_when_its_task_leaves_the_list() {
            let mut app = loaded(finished("a", 1));
            open_entry(&mut app, "Archive");
            app.on_stream(event(
                "d",
                "a",
                2,
                RunnerState::Archived,
                TaskEventKind::Created,
            ));
            assert!(app.overlay().is_none());
        }

        #[test]
        fn the_keys_of_the_window_are_in_the_key_map() {
            let press = |code| KeyEvent::new(code, KeyModifiers::NONE);
            assert_eq!(
                keymap::lookup(Context::Confirm, &press(KeyCode::Char('y'))),
                Some(Action::Accept)
            );
            assert_eq!(
                keymap::lookup(Context::Confirm, &press(KeyCode::Char('n'))),
                Some(Action::Cancel)
            );
            assert_eq!(
                keymap::lookup(Context::Confirm, &press(KeyCode::Esc)),
                Some(Action::Cancel)
            );
            assert!(
                Context::ALL.contains(&Context::Confirm),
                "the confirmation is a context of the map"
            );
            keymap::check_consistency(keymap::BINDINGS).expect("the key map stays consistent");
            let hints = keymap::hints(Context::Confirm);
            assert!(hints
                .iter()
                .any(|(keys, label)| keys == "y" && *label == "confirm"));
            assert!(hints
                .iter()
                .any(|(keys, label)| keys.starts_with('n') && *label == "cancel"));
        }
    }

    // -- choosing a step ------------------------------------------------------

    mod step_choice {
        use super::*;
        use narsor_protocol::controller::{StepKind, StepView};

        fn stopped_with_steps() -> TaskSummary {
            let mut task = runner_state("paused");
            let step = |id: &str, kind| StepView {
                id: id.to_string(),
                label: id.to_string(),
                kind,
            };
            task.steps = Some(vec![
                step("profile", StepKind::Profile),
                step("work", StepKind::Agent),
                step("check", StepKind::Script),
            ]);
            crate::task_app_support::offered(task)
        }

        #[test]
        fn the_steps_are_a_submenu_in_the_same_panel() {
            // Covers AE2.
            let mut app = loaded(stopped_with_steps());
            assert_eq!(open_entry(&mut app, "Change step"), Request::None);
            assert_eq!(panel(&app).form().heading(), "Actions › Change step");
            assert_eq!(panel_labels(&app), ["profile", "work", "check"]);
            let text = screen(&mut app, 120, 40);
            let frame_row = |text: &str| {
                text.lines()
                    .find(|row| row.contains('╭') && row.contains("Actions"))
                    .unwrap_or_else(|| panic!("no panel frame row:\n{text}"))
                    .to_string()
            };
            assert!(
                frame_row(&text).contains("Actions › Change step · step 1 of"),
                "{text}"
            );
            press(&mut app, KeyCode::Esc);
            let text = screen(&mut app, 120, 40);
            assert!(frame_row(&text).contains("Actions · step 1"), "{text}");
            assert!(!text.contains("Actions › Change step"), "{text}");
            assert_eq!(panel(&app).form().heading(), "Actions");
            assert!(panel_labels(&app).contains(&"Change step".to_string()));
        }

        #[test]
        fn a_profile_step_takes_a_comment_like_an_agent_step() {
            let mut app = loaded(stopped_with_steps());
            open_entry(&mut app, "Change step");
            pick(&mut app, "check");
            assert_eq!(
                stage(&app),
                Some(Stage::Confirm),
                "a script reads no comment"
            );
            press(&mut app, KeyCode::Esc);
            pick(&mut app, "profile");
            assert_eq!(
                stage(&app),
                Some(Stage::Fields),
                "a profile step runs an agent"
            );
            // The comment is optional: Enter goes on without it.
            assert_eq!(press(&mut app, KeyCode::Enter), Request::None);
            let request = act(press(&mut app, KeyCode::Enter));
            assert_eq!(
                request.send,
                ActionSend::Operator(OperatorCommand::SelectStep {
                    target: "profile".to_string(),
                    note: None,
                })
            );
        }

        #[test]
        fn the_comment_is_its_own_step_and_survives_going_back() {
            // Covers AE3.
            let mut app = loaded(stopped_with_steps());
            open_entry(&mut app, "Change step");
            pick(&mut app, "work");
            assert_eq!(panel(&app).form().step_text(), "step 2 of 3");
            typed(&mut app, "popraw testy");
            assert_eq!(app.key_context().base, Context::Form, "q and ? are text");
            assert_eq!(press(&mut app, KeyCode::Enter), Request::None);
            assert_eq!(panel(&app).form().step_text(), "step 3 of 3");
            let text = screen(&mut app, 120, 40);
            assert!(text.contains("Comment: popraw testy"), "{text}");

            press(&mut app, KeyCode::Esc);
            assert_eq!(stage(&app), Some(Stage::Fields));
            let fields = panel(&app).form().fields().expect("the fields");
            assert_eq!(fields.fields_of(0)[0].value(), "popraw testy");

            press(&mut app, KeyCode::Enter);
            let request = act(press(&mut app, KeyCode::Enter));
            assert_eq!(
                request.send,
                ActionSend::Operator(OperatorCommand::SelectStep {
                    target: "work".to_string(),
                    note: Some("popraw testy".to_string()),
                })
            );
        }

        #[test]
        fn a_refresh_keeps_the_field_its_text_and_the_focus() {
            // Covers AE7.
            let mut app = loaded(stopped_with_steps());
            open_entry(&mut app, "Change step");
            pick(&mut app, "work");
            typed(&mut app, "popraw");
            app.load(listing(vec![titled(stopped_with_steps(), "NAR-12")], "d"));
            assert_eq!(stage(&app), Some(Stage::Fields));
            assert_eq!(app.key_context().base, Context::Form);
            typed(&mut app, " to");
            let fields = panel(&app).form().fields().expect("the fields");
            assert_eq!(fields.fields_of(0)[0].value(), "popraw to");
        }

        #[test]
        fn an_action_gone_on_a_refresh_says_so_and_goes_back_a_level() {
            let mut app = loaded(stopped_with_steps());
            open_entry(&mut app, "Change step");
            app.load(listing(vec![titled(running("a", 1), "NAR-12")], "d"));
            assert!(
                note(&app).contains("is no longer available"),
                "{}",
                note(&app)
            );
            assert_eq!(panel(&app).form().heading(), "Actions");
            assert_eq!(stage(&app), Some(Stage::Choice));
        }
    }

    // -- manual transitions --------------------------------------------------

    mod transitions {
        use super::*;

        const TRANSITION: &str = "Choose exit";
        const OVERRIDE: &str = "Override: dowolny stan";

        fn offered(override_targets: Option<&[&str]>) -> TaskSummary {
            with_transitions(
                running("a", 1),
                "review",
                &[
                    ("approved", "ship", Some("Zatwierdza i wypuszcza zmianę.")),
                    ("revise", "implement", None),
                ],
                override_targets,
            )
        }

        #[test]
        fn the_exit_choice_is_one_entry_with_no_submenu_and_no_override() {
            let mut app = loaded(offered(Some(&["plan", "ship"])));
            ch(&mut app, '.');
            let labels = panel_labels(&app);
            assert!(labels.contains(&TRANSITION.to_string()), "{labels:?}");
            assert!(!labels.contains(&OVERRIDE.to_string()), "{labels:?}");

            // Choosing it leaves the menu: the exits are chosen in the
            // answer panel of the task.
            assert_eq!(pick(&mut app, TRANSITION), Request::None);
            assert!(app.overlay().is_none());
        }

        #[test]
        fn a_state_without_exits_has_no_transition() {
            assert!(!panel_of(running("a", 1)).contains(&TRANSITION.to_string()));
        }

        /// A running task with a link, which offers a pause; the same task
        /// finished (no pause) when `pausable` is false.
        fn linked(pausable: bool) -> TaskSummary {
            let task = if pausable {
                running("a", 1)
            } else {
                finished("a", 1)
            };
            with_header_workspaces(
                task,
                vec![with_pr(
                    header_workspace("code", "orders-api", "feat/x"),
                    "https://gitlab.example/g/api/-/merge_requests/42",
                )],
            )
        }

        /// The pause is open for its confirmation, then a refresh takes the
        /// pause away.
        fn exits_gone() -> TaskApp {
            let mut app = loaded(linked(true));
            open_entry(&mut app, "Pause");
            assert_eq!(stage(&app), Some(Stage::Confirm));
            app.load(listing(vec![titled(linked(false), "NAR-12")], "d"));
            assert!(
                note(&app).contains("is no longer available"),
                "{}",
                note(&app)
            );
            assert_eq!(panel(&app).form().heading(), "Actions");
            assert!(!panel_labels(&app).contains(&"Pause".to_string()));
            app
        }

        #[test]
        fn enters_meant_for_a_transition_gone_on_a_refresh_send_nothing() {
            let mut app = exits_gone();
            assert_eq!(
                panel(&app).form().chooser().selected(),
                0,
                "the highlight starts again from the top, not where the transition was"
            );
            assert_eq!(press(&mut app, KeyCode::Enter), Request::None);
            assert_eq!(press(&mut app, KeyCode::Enter), Request::None);
            assert_eq!(stage(&app), Some(Stage::Choice), "nothing was chosen");
            assert!(app.overlay().and_then(Overlay::actions).is_some());
            assert_eq!(ch(&mut app, '2'), Request::None);
            assert_eq!(
                panel(&app).form().chooser().selected(),
                0,
                "a digit picks nothing"
            );
        }

        #[test]
        fn menu_shortcuts_meant_for_a_field_wait_after_a_refresh_takes_the_entry() {
            let mut app = exits_gone();
            assert_eq!(ch(&mut app, 'o'), Request::None);
            assert!(
                app.overlay().and_then(Overlay::actions).is_some(),
                "o does not replace the panel with the links"
            );
        }

        #[test]
        fn j_and_k_typed_for_a_gone_field_do_not_open_the_shortcuts_again() {
            // "jutro o 2": the `j` must not let the `o` open the links.
            let mut app = exits_gone();
            assert_eq!(ch(&mut app, 'j'), Request::None);
            assert_eq!(ch(&mut app, 'o'), Request::None);
            assert!(
                matches!(app.overlay(), Some(Overlay::Actions(_))),
                "o after j does not replace the panel with the links"
            );

            let mut app = exits_gone();
            assert_eq!(ch(&mut app, 'j'), Request::None);
            assert_eq!(press(&mut app, KeyCode::Enter), Request::None);
            assert_eq!(
                stage(&app),
                Some(Stage::Choice),
                "Enter after j chose nothing"
            );
            assert!(panel(&app).form().is_disarmed());
        }

        #[test]
        fn the_queue_moves_wait_after_a_refresh_takes_the_entry() {
            let mut app = app();
            // The server offers a queued task no transition: the test lends
            // it the one of a running task, so a refresh can take it away.
            let transition = running("a", 1)
                .actions
                .unwrap()
                .into_iter()
                .find(|offer| offer.label.as_deref() == Some("Pause"))
                .expect("the pause of a running task");
            let mut first = queued("a", 1);
            first.actions.as_mut().unwrap().push(transition);
            app.load(listing(vec![first, queued("b", 2)], "c"));
            open_entry(&mut app, "Pause");
            assert_eq!(stage(&app), Some(Stage::Confirm));
            app.load(listing(vec![queued("a", 1), queued("b", 2)], "d"));
            assert!(panel(&app).form().is_disarmed());

            for sign in ['-', '+'] {
                assert_eq!(ch(&mut app, sign), Request::None, "{sign}");
                assert!(
                    matches!(app.overlay(), Some(Overlay::Actions(_))),
                    "{sign} keeps the panel"
                );
            }

            press(&mut app, KeyCode::Down);
            let request = ch(&mut app, '-');
            assert!(matches!(request, Request::Move(_)), "{request:?}");
        }

        #[test]
        fn moving_on_the_list_after_a_refresh_lets_the_operator_choose_again() {
            let mut app = exits_gone();
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Up);
            assert_eq!(press(&mut app, KeyCode::Enter), Request::None);
            assert_ne!(
                stage(&app),
                Some(Stage::Choice),
                "Enter chooses again once the operator moved: {:?}",
                panel(&app).form().heading()
            );
            close_all(&mut app);
            let mut app = exits_gone();
            ch(&mut app, 'o');
            assert!(
                matches!(app.overlay(), Some(Overlay::Actions(_))),
                "still waiting"
            );
            press(&mut app, KeyCode::Down);
            ch(&mut app, 'o');
            assert_eq!(
                panel(&app).form().heading(),
                "Actions › Open the link",
                "o is the link again after a move"
            );
        }
    }

    // -- links -----------------------------------------------------------------

    mod links {
        use super::*;

        /// The links are reached through the task context menu (`.`, then `o`).
        fn open_links(app: &mut TaskApp) -> Request {
            ch(app, '.');
            ch(app, 'o')
        }

        #[test]
        fn o_on_the_list_does_nothing() {
            let task = with_header_workspaces(
                running("a", 1),
                vec![with_pr(
                    header_workspace("code", "orders-api", "feat/x"),
                    "https://gitlab.example/g/api/-/merge_requests/42",
                )],
            );
            let mut app = loaded(task);
            assert_eq!(ch(&mut app, 'o'), Request::None);
            assert!(app.overlay().is_none());
            assert_eq!(app.notifier().latest(), None);
        }

        #[test]
        fn the_menu_link_without_a_link_value_says_why() {
            let mut app = loaded(running("a", 1));
            assert_eq!(open_links(&mut app), Request::None);
            assert_eq!(note(&app), "link: the task has no PR link yet");
            let unresolved = with_header_workspaces(
                running("a", 1),
                vec![header_workspace("code", "orders-api", "main")],
            );
            let mut app = loaded(unresolved);
            assert_eq!(open_links(&mut app), Request::None);
            assert_eq!(note(&app), "link: the task has no PR link yet");
            assert!(
                matches!(app.overlay(), Some(Overlay::Actions(_))),
                "the menu stays open"
            );
        }

        #[test]
        fn the_link_submenu_lists_one_link_per_pull_request_and_opens_the_chosen_one() {
            let task = with_header_workspaces(
                running("a", 1),
                vec![
                    with_pr(
                        header_workspace("code", "orders-api", "feat/x"),
                        "https://gitlab.example/g/api/-/merge_requests/42",
                    ),
                    header_workspace("tests", "orders-tests", "main"),
                    with_pr(
                        header_workspace("docs", "orders-docs", "feat/x"),
                        "https://docs.example/x",
                    ),
                ],
            );
            let mut app = loaded(task);
            ch(&mut app, '.');
            let last = panel_labels(&app).len();
            ch(&mut app, char::from_digit(last as u32, 10).unwrap());
            assert_eq!(press(&mut app, KeyCode::Enter), Request::None);
            assert_eq!(panel(&app).form().heading(), "Actions › Open the link");
            assert_eq!(
                panel_labels(&app),
                ["[code] PR #42", "[docs] PR"],
                "the workspace without an address is not offered"
            );
            ch(&mut app, '2');
            let Request::OpenLink(link) = press(&mut app, KeyCode::Enter) else {
                panic!("a link was expected");
            };
            assert_eq!(link.url, "https://docs.example/x");
            assert_eq!(link.label, "[docs] PR");
            assert!(app.overlay().is_none());
        }

        #[test]
        fn esc_in_the_link_submenu_goes_back_to_the_actions() {
            let mut app = loaded(with_pull_request(running("a", 1)));
            open_links(&mut app);
            assert_eq!(panel_labels(&app), ["[code] PR #42"]);
            press(&mut app, KeyCode::Esc);
            assert_eq!(panel(&app).form().heading(), "Actions");
            assert_eq!(
                panel_labels(&app),
                ["Pause", "Stop", "Clone", "Open the link"]
            );
        }

        #[test]
        fn a_paste_on_the_links_opens_none_and_leaves_the_list_open() {
            let task = with_header_workspaces(
                running("a", 1),
                vec![
                    with_pr(
                        header_workspace("code", "orders-api", "feat/x"),
                        "https://gitlab.example/g/api/-/merge_requests/42",
                    ),
                    with_pr(
                        header_workspace("docs", "orders-docs", "feat/x"),
                        "https://docs.example/x",
                    ),
                ],
            );
            let mut app = loaded(task);
            open_links(&mut app);
            app.on_paste("2\n");
            let Some(Overlay::Actions(_)) = app.overlay() else {
                panic!("a paste neither opens a link nor closes the list");
            };
            assert_eq!(
                app.overlay().unwrap().chooser().unwrap().selected(),
                0,
                "a paste picks nothing from the list"
            );
            let Request::OpenLink(link) = press(&mut app, KeyCode::Enter) else {
                panic!("a link was expected");
            };
            assert_eq!(
                link.label, "[code] PR #42",
                "the list's own keys still work"
            );
        }

        #[tokio::test]
        async fn a_link_that_is_not_http_is_never_handed_to_a_browser() {
            let mut app = loaded(running("a", 1));
            app.perform(Request::OpenLink(
                narsor::tui::task_app::actions::LinkRequest {
                    label: "Zły".to_string(),
                    url: "file:///etc/passwd".to_string(),
                },
            ))
            .await;
            assert_eq!(app.notifier().latest().unwrap().severity, Severity::Error);
            assert!(note(&app).contains("unsafe"), "{}", note(&app));
        }
    }

    // -- without a connection -------------------------------------------------

    mod without_a_connection {
        use super::*;

        fn disconnected(task: TaskSummary) -> TaskApp {
            let mut app = loaded(task);
            app.on_stream(Some(Err(ClientError::Unavailable("down".into()))));
            assert!(!app.connection().is_live());
            app
        }

        #[test]
        fn every_mutation_is_blocked_with_the_reason() {
            for (label, task) in [
                ("Pause", running("a", 1)),
                ("Stop", running("a", 1)),
                ("Archive", finished("a", 1)),
                ("Start again", runner_state("interrupted")),
            ] {
                let mut app = disconnected(task);
                assert_eq!(open_entry(&mut app, label), Request::None, "{label}");
                assert!(note(&app).contains("blocked"), "{label}: {}", note(&app));
                assert_eq!(
                    stage(&app),
                    Some(Stage::Choice),
                    "{label}: only the panel stays, nothing else opens"
                );
            }
        }

        #[test]
        fn the_menu_greys_out_what_changes_state_and_leaves_the_links() {
            let task = with_pull_request(running("a", 1));
            let mut app = disconnected(task);
            ch(&mut app, '.');
            let chooser = app.overlay().unwrap().chooser().unwrap();
            let pause = chooser
                .items()
                .iter()
                .find(|item| item.label == "Pause")
                .unwrap();
            assert!(
                pause
                    .unavailable
                    .as_deref()
                    .is_some_and(|reason| reason.contains("blocked")),
                "{:?}",
                pause.unavailable
            );
            let link = chooser
                .items()
                .iter()
                .find(|item| item.label == "Open the link")
                .unwrap();
            assert_eq!(link.unavailable, None, "opening a link changes nothing");

            // And it comes back with the connection.
            app.on_stream(event(
                "d",
                "a",
                2,
                RunnerState::Running,
                TaskEventKind::Created,
            ));
            let chooser = app.overlay().unwrap().chooser().unwrap();
            assert!(chooser
                .items()
                .iter()
                .find(|item| item.label == "Pause")
                .unwrap()
                .unavailable
                .is_none());
        }
    }

    // -- the verdict of the runner ---------------------------------------------

    mod verdicts {
        use super::*;

        fn queued_command(id: &str, command: OperatorCommand) -> OperatorCommandView {
            OperatorCommandView {
                command_id: id.to_string(),
                command,
                status: OperatorCommandStatus::Queued,
                submitted_at: super::super::task_app_support::at(),
                updated_at: super::super::task_app_support::at(),
                detail: None,
            }
        }

        fn command(app: &TaskApp) -> OperatorCommandView {
            app.list().tasks()[0].operator_commands[0].clone()
        }

        #[test]
        fn queued_and_resolved_events_patch_the_row_and_the_bar_tells_the_verdict() {
            let mut app = loaded(running("a", 1));
            app.on_stream(event(
                "d",
                "a",
                2,
                RunnerState::Running,
                TaskEventKind::OperatorCommandQueued {
                    command_id: "command-1".to_string(),
                    command: OperatorCommand::Interrupt,
                    requested_by: OwnerRef::new("local"),
                },
            ));
            assert_eq!(command(&app).status, OperatorCommandStatus::Queued);
            assert!(!app.refresh_wanted(), "queueing is patched, not re-read");

            app.on_stream(event(
                "e",
                "a",
                3,
                RunnerState::Running,
                TaskEventKind::OperatorCommandResolved {
                    command_id: "command-1".to_string(),
                    status: OperatorCommandStatus::Applied,
                    detail: None,
                },
            ));
            assert_eq!(command(&app).status, OperatorCommandStatus::Applied);
            assert_eq!(note(&app), "NAR-12: step interruption done");
            assert_eq!(app.notifier().latest().unwrap().severity, Severity::Success);
            assert_eq!(app.cursor(), Some("e"));
        }

        #[test]
        fn a_command_the_runner_rejects_is_reported_with_its_reason() {
            let mut app = loaded(running("a", 1));
            app.on_stream(event(
                "d",
                "a",
                2,
                RunnerState::Running,
                TaskEventKind::OperatorCommandQueued {
                    command_id: "command-1".to_string(),
                    command: OperatorCommand::Transition {
                        target: "ship".to_string(),
                        forced: false,
                        reason: None,
                    },
                    requested_by: OwnerRef::new("local"),
                },
            ));
            app.on_stream(event(
                "e",
                "a",
                3,
                RunnerState::Running,
                TaskEventKind::OperatorCommandResolved {
                    command_id: "command-1".to_string(),
                    status: OperatorCommandStatus::Rejected,
                    detail: Some("the execution moved on\u{1b}[31m already".to_string()),
                },
            ));
            let text = note(&app);
            assert!(
                text.contains("transition to \"ship\" rejected by the runner"),
                "{text}"
            );
            assert!(text.contains("the execution moved on"), "{text}");
            assert!(!text.contains('\u{1b}'), "{text:?}");
            assert_eq!(app.notifier().latest().unwrap().severity, Severity::Error);
            let command = command(&app);
            assert_eq!(command.status, OperatorCommandStatus::Rejected);
        }

        #[test]
        fn a_rejection_without_a_reason_says_so() {
            let mut app = loaded(running("a", 1));
            app.list_mut().note_operator_command(
                "a",
                queued_command("command-1", OperatorCommand::Interrupt),
            );
            app.on_stream(event(
                "d",
                "a",
                2,
                RunnerState::Running,
                TaskEventKind::OperatorCommandResolved {
                    command_id: "command-1".to_string(),
                    status: OperatorCommandStatus::Rejected,
                    detail: None,
                },
            ));
            assert!(note(&app).contains("no reason given"), "{}", note(&app));
        }

        #[test]
        fn a_verdict_is_told_once() {
            let mut app = loaded(running("a", 1));
            app.list_mut().note_operator_command(
                "a",
                queued_command("command-1", OperatorCommand::Interrupt),
            );
            let resolved = |cursor: &str, sequence| {
                event(
                    cursor,
                    "a",
                    sequence,
                    RunnerState::Running,
                    TaskEventKind::OperatorCommandResolved {
                        command_id: "command-1".to_string(),
                        status: OperatorCommandStatus::Applied,
                        detail: None,
                    },
                )
            };
            app.on_stream(resolved("d", 2));
            app.on_stream(event(
                "e",
                "a",
                3,
                RunnerState::Running,
                TaskEventKind::Created,
            ));
            let before = app.notifier().latest().unwrap().at;
            app.on_stream(resolved("f", 4));
            assert_eq!(
                app.notifier().latest().unwrap().at,
                before,
                "a settled command does not notify again"
            );
        }

        #[test]
        fn a_verdict_on_a_command_the_row_does_not_know_asks_for_a_read() {
            let mut app = loaded(running("a", 1));
            app.on_stream(event(
                "d",
                "a",
                2,
                RunnerState::Running,
                TaskEventKind::OperatorCommandResolved {
                    command_id: "command-9".to_string(),
                    status: OperatorCommandStatus::Applied,
                    detail: None,
                },
            ));
            assert!(app.refresh_wanted());
            assert!(
                note(&app).contains("operator command done"),
                "{}",
                note(&app)
            );
        }

        #[test]
        fn an_applied_transition_says_the_runner_goes_on() {
            let mut app = loaded(running("a", 1));
            app.list_mut().note_operator_command(
                "a",
                queued_command(
                    "command-1",
                    OperatorCommand::Transition {
                        target: "ship".to_string(),
                        forced: true,
                        reason: Some("bo".to_string()),
                    },
                ),
            );
            app.on_stream(event(
                "d",
                "a",
                2,
                RunnerState::Running,
                TaskEventKind::OperatorCommandResolved {
                    command_id: "command-1".to_string(),
                    status: OperatorCommandStatus::Applied,
                    detail: None,
                },
            ));
            let text = note(&app);
            assert!(text.contains("override to \"ship\" done"), "{text}");
            assert!(text.contains("the runner continues"), "{text}");
        }
    }

    // -- the reasons of early refusals ------------------------------------------

    mod refusals {
        use super::*;

        #[test]
        fn every_early_refusal_of_the_control_plane_has_words() {
            for (code, expected) in [
                ("override_reason_required", "override needs a reason"),
                ("override_not_allowed", "override is not allowed here"),
                ("illegal_transition", "is not allowed"),
                ("missing_target", "has no target state"),
                ("stale_generation", "changed in the meantime"),
                ("idempotency_key_reused", "key was already used"),
            ] {
                let text = refusal_reason(&ClientError::Request {
                    code: code.to_string(),
                    message: "detail from the server".to_string(),
                });
                assert!(text.contains(expected), "{code}: {text}");
                assert!(text.contains("detail from the server"), "{code}: {text}");
                let refused = refusal_reason(&ClientError::Refused {
                    code: code.to_string(),
                    message: String::new(),
                });
                assert!(!refused.contains("()"), "{code}: {refused}");
            }
            assert_eq!(
                refusal_reason(&ClientError::Refused {
                    code: "operator_command_refused".to_string(),
                    message: "the task is paused; resume it first".to_string(),
                }),
                "the task is paused; resume it first"
            );
        }
    }

    // -- against a served control plane ------------------------------------------
}

/// U12: the *Conductor* tab — the chat, the decisions with their undo, the
/// harness, and what it says when there is no conductor.
mod task_app_conductor {
    use std::time::{Duration, Instant};

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use serde_json::{json, Value};

    use narsor::api::{ApiClient, ClientError};
    use narsor::tui::chat::UndoState;
    use narsor::tui::keymap::{self, Action, Context};
    use narsor::tui::task_app::actions::{ActionRequest, ActionSend, Overlay};
    use narsor::tui::task_app::detail::DetailRead;
    use narsor::tui::task_app::notify::Severity;
    use narsor::tui::task_app::panel::Submit;
    use narsor::tui::task_app::{DetailTab, Focus, Request, TaskApp};
    use narsor::tui::transcript::TranscriptPresentation;
    use narsor_engine::controller_protocol::{
        ConversationUnavailableReason, ExecutionEventsSource, TaskSummary,
    };
    use narsor_engine::domain::ExecutionStatus;
    use narsor_engine::orchestration::{
        AttentionKind, OperatorCommand, OwnerRef, RunnerState, TaskEventKind,
    };
    use narsor_protocol::controller::ConductorReadResponse;
    use narsor_protocol::controller::ConductorView;

    use super::task_app_support::{
        chat_entry, conductor_view, event, listing, task, titled, waiting_on, with_conductor,
        with_controller, with_runner, without_conductor,
    };

    fn app() -> TaskApp {
        TaskApp::new(
            ApiClient::new("127.0.0.1:9".parse().unwrap(), "token"),
            "local",
            None,
        )
    }

    /// One key. An `Enter` that asks for the confirmation of a send is
    /// answered with the `Enter` of the window, so a test that says "Enter
    /// sends" still reads so; the window itself is tested with `on_key`.
    fn press(app: &mut TaskApp, code: KeyCode) -> Request {
        let request = app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
        if code == KeyCode::Enter && request == Request::None && app.form_confirming() {
            return app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        }
        request
    }

    fn ch(app: &mut TaskApp, character: char) -> Request {
        press(app, KeyCode::Char(character))
    }

    fn typed(app: &mut TaskApp, text: &str) {
        for character in text.chars() {
            ch(app, character);
        }
    }

    fn note(app: &TaskApp) -> String {
        app.notifier()
            .latest()
            .map(|note| note.text.clone())
            .unwrap_or_default()
    }

    fn act(request: Request) -> ActionRequest {
        match request {
            Request::Act(request) => *request,
            other => panic!("an action was expected, got {other:?}"),
        }
    }

    fn sent_command(request: Request) -> OperatorCommand {
        match act(request).send {
            ActionSend::Operator(command) => command,
            other => panic!("an operator command was expected, got {other:?}"),
        }
    }

    fn running(id: &str, rank: u32) -> TaskSummary {
        with_conductor(with_runner(
            with_controller(task(id, "running", rank)),
            ExecutionStatus::Running,
            "review",
        ))
    }

    /// An app over the running task `a`, on the details of the *Conductor* tab.
    fn tab_app() -> TaskApp {
        let mut app = app();
        app.load(listing(vec![titled(running("a", 1), "NAR-12")], "c"));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.focus(), Focus::Details);
        app.detail_mut().set_tab(DetailTab::Conductor);
        app
    }

    #[test]
    fn tab_opens_and_leaves_the_conductor_box_and_never_reaches_the_panel() {
        let mut app = app();
        let task = waiting_on(running("a", 1), AttentionKind::Question, "review", None);
        app.load(listing(vec![titled(task, "NAR-12")], "c"));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.focus(), Focus::Details);
        app.detail_mut().set_tab(DetailTab::Conductor);
        let revision = app.list().selected().unwrap().revision;
        app.on_detail_read(
            "a",
            revision,
            DetailRead::Conductor(Ok(ConductorReadResponse::Available {
                conductor: Box::new(conductor_view(vec![], json!({}))),
                source: ExecutionEventsSource::Runner,
            })),
        );
        if app.panel_focused() {
            press(&mut app, KeyCode::Tab);
        }

        // AE1, R7: `Tab` opens the box and leaves it; the panel of the
        // waiting task never takes the keys on this tab.
        assert!(!app.panel_focused());
        press(&mut app, KeyCode::Tab);
        typed(&mut app, "zachowaj tę wiadomość");
        assert!(app.detail().view("a").unwrap().conductor().is_typing());
        press(&mut app, KeyCode::Tab);
        assert!(!app.panel_focused(), "Tab does not move into the panel");
        assert!(
            !app.detail().view("a").unwrap().conductor().is_typing(),
            "Tab leaves the box"
        );
        assert_eq!(
            app.detail().view("a").unwrap().conductor().draft(),
            "zachowaj tę wiadomość"
        );
        assert!(screen(&mut app, 120, 40).contains("✎ draft: zachowaj tę wiadomość"));
        app.on_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));
        assert!(
            app.detail().view("a").unwrap().conductor().is_typing(),
            "Shift+Tab opens the box again"
        );
        app.on_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));
        assert!(!app.detail().view("a").unwrap().conductor().is_typing());
        // `c` is not a key of the tab any more, and `Enter` reads, not writes.
        ch(&mut app, 'c');
        assert!(!app.detail().view("a").unwrap().conductor().is_typing());
        press(&mut app, KeyCode::Enter);
        assert!(!app.detail().view("a").unwrap().conductor().is_typing());
        // R3: `Esc` in the box keeps the text; `Esc` outside goes to the list.
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::Esc);
        assert_eq!(
            app.detail().view("a").unwrap().conductor().draft(),
            "zachowaj tę wiadomość"
        );
        assert_eq!(app.focus(), Focus::Details);
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.focus(), Focus::List);
    }

    #[test]
    fn shift_delete_clears_the_conductor_box_while_typing_and_not_the_kept_draft() {
        let mut app = tab_app();
        read(&mut app, conductor_view(vec![], json!({})));
        press(&mut app, KeyCode::Tab);
        typed(&mut app, "napisane");
        assert!(screen(&mut app, 120, 40).contains("Shift+Delete clear draft"));
        app.on_key(KeyEvent::new(KeyCode::Delete, KeyModifiers::SHIFT));
        assert_eq!(conductor(&app).draft(), "");
        assert!(conductor(&app).is_typing(), "the box keeps the keys");
        assert_eq!(note(&app), "draft cleared");
        assert!(!app.detail().has_drafts());

        typed(&mut app, "zostaje");
        press(&mut app, KeyCode::Esc);
        assert!(!conductor(&app).is_typing());
        app.on_key(KeyEvent::new(KeyCode::Delete, KeyModifiers::SHIFT));
        assert_eq!(conductor(&app).draft(), "zostaje");
    }

    fn revision(app: &TaskApp) -> u64 {
        app.list().selected().expect("a selection").revision
    }

    fn read(app: &mut TaskApp, view: ConductorView) {
        read_response(
            app,
            Ok(ConductorReadResponse::Available {
                conductor: Box::new(view),
                source: ExecutionEventsSource::Runner,
            }),
        );
    }

    fn read_response(app: &mut TaskApp, result: Result<ConductorReadResponse, ClientError>) {
        let revision = revision(app);
        app.on_detail_read("a", revision, DetailRead::Conductor(result));
    }

    fn conductor(app: &TaskApp) -> &narsor::tui::task_app::tabs::conductor::Conductor {
        app.detail().view("a").expect("details").conductor()
    }

    fn screen(app: &mut TaskApp, width: u16, height: u16) -> String {
        use narsor::tui::style::Styles;
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| {
                narsor::tui::task_app::layout::render(
                    frame,
                    app,
                    &Styles::new(false),
                    Instant::now(),
                )
            })
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        buffer
            .content()
            .chunks(usize::from(width))
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn decision_entry(id: &str, sequence: u64, decision_id: &str) -> Value {
        chat_entry(
            id,
            sequence,
            "conductor",
            "decision",
            "Wybrano wyjście approved",
            Some(json!({
                "kind": "choose_output",
                "decision_id": decision_id,
                "output_label": "approved",
                "confidence": "high",
                "rationale": "Testy przeszły."
            })),
        )
    }

    fn decision_view(decision_id: &str, undone: bool, undoable: bool) -> Value {
        json!({
            "decision_id": decision_id,
            "kind": "choose_output",
            "text": "Wybrano wyjście approved",
            "at": "2026-10-09T12:00:00Z",
            "confidence": "high",
            "rationale": "Testy przeszły.",
            "undone": undone,
            "undoable": undoable
        })
    }

    // -- a paste -----------------------------------------------------------

    mod paste {
        use super::*;

        #[test]
        fn a_paste_into_the_message_box_is_a_draft_not_a_message() {
            let mut app = tab_app();
            read(&mut app, conductor_view(vec![], json!({})));
            press(&mut app, KeyCode::Tab);
            app.on_paste("Czy revise?\nq");
            assert_eq!(conductor(&app).draft(), "Czy revise?\nq");
            assert!(conductor(&app).is_typing(), "the keys stay in the box");
            assert!(app
                .detail()
                .draft("a")
                .is_some_and(|draft| draft.contains("Czy revise?\nq")));
            let request = act(press(&mut app, KeyCode::Enter));
            assert_eq!(
                request.send,
                ActionSend::Operator(OperatorCommand::ConductorChat {
                    text: "Czy revise?\nq".to_string(),
                    thread_id: None,
                    new_thread: false,
                })
            );
        }

        #[test]
        fn a_paste_outside_the_message_box_is_ignored() {
            let mut app = tab_app();
            read(&mut app, conductor_view(vec![], json!({})));
            assert!(!conductor(&app).is_typing());
            app.on_paste("c\nq\nq\n");
            assert_eq!(conductor(&app).draft(), "");
            assert!(!conductor(&app).is_typing());
            assert!(!app.should_quit());
        }

        /// The view menu takes the paste first, as it takes the keys: the
        /// box below it gets nothing, and has the keys again after `Esc`.
        #[test]
        fn a_paste_while_the_view_menu_is_open_is_ignored() {
            use narsor::tui::task_app::view_menu::MenuItem;

            let mut app = tab_app();
            read(&mut app, conductor_view(vec![], json!({})));
            press(&mut app, KeyCode::Tab);
            app.open_view_menu(MenuItem::Quit);
            app.on_paste("tekst");
            assert_eq!(conductor(&app).draft(), "");
            assert!(app.view_menu().is_open());
            press(&mut app, KeyCode::Esc);
            assert!(!app.view_menu().is_open());
            assert!(conductor(&app).is_typing());
        }

        /// AE4: `Alt+0` does not reach past a text field; out of it, it
        /// opens the view menu.
        #[test]
        fn alt_0_opens_the_view_menu_only_outside_the_message_box() {
            let mut app = tab_app();
            read(&mut app, conductor_view(vec![], json!({})));
            press(&mut app, KeyCode::Tab);
            typed(&mut app, "ab");
            let alt_0 = KeyEvent::new(KeyCode::Char('0'), KeyModifiers::ALT);
            app.on_key(alt_0);
            assert!(!app.view_menu().is_open());
            assert_eq!(conductor(&app).draft(), "ab");

            press(&mut app, KeyCode::Esc);
            assert!(!conductor(&app).is_typing());
            app.on_key(alt_0);
            assert!(app.view_menu().is_open());
        }

        #[test]
        fn a_paste_picks_nothing_from_the_menu() {
            let mut app = app();
            app.load(listing(vec![titled(running("a", 1), "NAR-12")], "c"));
            ch(&mut app, '.');
            let Some(Overlay::Actions(_)) = app.overlay() else {
                panic!("the menu should be open");
            };
            let before = app.overlay().unwrap().chooser().unwrap().selected();
            app.on_paste("2\n");
            let Some(Overlay::Actions(_)) = app.overlay() else {
                panic!("the menu is still open");
            };
            assert_eq!(app.overlay().unwrap().chooser().unwrap().selected(), before);
        }
    }

    // -- the chat ----------------------------------------------------------

    mod chat {
        use super::*;

        #[test]
        fn a_message_goes_out_as_a_conductor_chat_exactly_as_typed() {
            let mut app = tab_app();
            read(&mut app, conductor_view(vec![], json!({})));
            press(&mut app, KeyCode::Tab);
            assert!(conductor(&app).is_typing());
            assert_eq!(
                app.key_context().base,
                Context::Form,
                "typing inherits no global key"
            );

            typed(&mut app, "  Czy revise? q");
            app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
            typed(&mut app, "Dziękuję  ");
            let request = act(press(&mut app, KeyCode::Enter));
            assert_eq!(
                request.send,
                ActionSend::Operator(OperatorCommand::ConductorChat {
                    text: "  Czy revise? q\nDziękuję  ".to_string(),
                    thread_id: None,
                    new_thread: false,
                }),
                "what the operator typed is sent without a change"
            );
            assert_eq!(request.verb, "message to the conductor");
            assert!(
                app.detail().has_drafts(),
                "the text stays until the control plane took it"
            );

            let again = act(press(&mut app, KeyCode::Enter));
            assert_eq!(
                again.key, request.key,
                "a retry of the same message reuses its key"
            );
        }

        #[test]
        fn the_operators_entry_and_then_the_conductors_answer_have_their_roles() {
            let mut app = tab_app();
            read(
                &mut app,
                conductor_view(
                    vec![chat_entry(
                        "m1",
                        1,
                        "operator",
                        "message",
                        "Czy revise?",
                        None,
                    )],
                    json!({ "unanswered_chat": ["m1"] }),
                ),
            );
            assert!(conductor(&app).awaits_answer());
            read(
                &mut app,
                conductor_view(
                    vec![chat_entry(
                        "m2",
                        2,
                        "conductor",
                        "message",
                        "Raczej revise — brak planu.",
                        None,
                    )],
                    json!({}),
                ),
            );
            let presentations: Vec<_> = conductor(&app)
                .transcript()
                .entries()
                .iter()
                .map(|entry| entry.presentation)
                .collect();
            assert_eq!(
                presentations,
                [
                    TranscriptPresentation::Operator,
                    TranscriptPresentation::Conductor
                ]
            );
            assert!(!conductor(&app).awaits_answer());
            let text = screen(&mut app, 120, 30);
            assert!(
                text.contains("USER") && text.contains("Czy revise?"),
                "{text}"
            );
            assert!(
                text.contains("CONDUCTOR") && text.contains("Raczej revise"),
                "{text}"
            );
        }

        #[test]
        fn what_was_typed_survives_a_refresh_and_a_visit_to_another_task() {
            let mut app = tab_app();
            read(&mut app, conductor_view(vec![], json!({})));
            press(&mut app, KeyCode::Tab);
            typed(&mut app, "pół zdania");
            press(&mut app, KeyCode::Esc);
            assert!(!conductor(&app).is_typing(), "Esc leaves the box");
            assert_eq!(conductor(&app).draft(), "pół zdania");
            assert_eq!(app.detail().draft("a"), Some("pół zdania"));

            app.load(listing(vec![titled(running("a", 1), "NAR-12")], "d"));
            assert_eq!(
                conductor(&app).draft(),
                "pół zdania",
                "a refresh keeps the draft"
            );
            assert!(app.detail().has_drafts());
            assert!(screen(&mut app, 120, 30).contains("draft: pół zdania"));

            press(&mut app, KeyCode::Tab);
            typed(&mut app, " i reszta");
            assert_eq!(conductor(&app).draft(), "pół zdania i reszta");
        }

        #[test]
        fn q_and_the_question_mark_are_text_while_typing_then_quit_requires_a_second_q() {
            let mut app = tab_app();
            read(&mut app, conductor_view(vec![], json!({})));
            press(&mut app, KeyCode::Tab);
            typed(&mut app, "q?");
            assert!(!app.should_quit());
            assert!(!app.is_help_open());
            assert_eq!(conductor(&app).draft(), "q?");

            press(&mut app, KeyCode::Esc);
            ch(&mut app, 'q');
            assert!(!app.should_quit(), "the first q opens confirmation");
            ch(&mut app, 'q');
            assert!(app.should_quit());
        }

        #[test]
        fn a_blank_message_is_not_sent() {
            let mut app = tab_app();
            read(&mut app, conductor_view(vec![], json!({})));
            press(&mut app, KeyCode::Tab);
            typed(&mut app, "   ");
            assert_eq!(press(&mut app, KeyCode::Enter), Request::None);
            assert!(conductor(&app).is_typing());
        }

        #[test]
        fn nothing_from_the_conductor_reaches_the_screen_with_a_terminal_control() {
            let mut app = tab_app();
            read(
                &mut app,
                conductor_view(
                    vec![chat_entry(
                        "m1",
                        1,
                        "conductor",
                        "message",
                        "ok\u{1b}[31m czerwony\u{202e}tekst\u{200b}",
                        None,
                    )],
                    json!({ "harness": "cla\u{1b}]8;;x\u{7}ude" }),
                ),
            );
            let text = screen(&mut app, 120, 30);
            assert!(text.contains("czerwony"), "{text}");
            assert!(
                !text
                    .chars()
                    .any(|c| c.is_control() && c != '\n' || "\u{202e}\u{200b}".contains(c)),
                "{text:?}"
            );
        }
    }

    // -- decisions and their undo ----------------------------------------------

    mod decisions {
        use super::*;

        fn with_decision() -> TaskApp {
            let mut app = tab_app();
            read(
                &mut app,
                conductor_view(
                    vec![decision_entry("e1", 1, "d1")],
                    json!({ "decisions": [decision_view("d1", false, true)] }),
                ),
            );
            app
        }

        #[test]
        fn undoing_a_decision_asks_with_its_confidence_and_sends_after_y() {
            let mut app = with_decision();
            assert_eq!(ch(&mut app, 'u'), Request::None);
            let window = app
                .overlay()
                .and_then(Overlay::confirmation)
                .expect("the window");
            assert!(
                window.heading().contains("Undo the conductor decision"),
                "{}",
                window.heading()
            );
            let text = screen(&mut app, 120, 30);
            assert!(text.contains("Conductor confidence: high"), "{text}");
            assert!(text.contains("Rationale: Testy przeszły."), "{text}");
            assert!(text.contains("side effects"), "{text}");

            ch(&mut app, 'n');
            assert!(app.overlay().is_none(), "n takes it back");
            ch(&mut app, 'u');
            let command = sent_command(ch(&mut app, 'y'));
            assert_eq!(
                command,
                OperatorCommand::UndoDecision {
                    decision_id: "d1".to_string()
                }
            );
        }

        #[test]
        fn the_undo_comes_back_as_an_entry_and_the_decision_is_marked_undone() {
            let mut app = with_decision();
            assert!(matches!(
                conductor(&app).items()[0].undo,
                Some(UndoState::Undoable { .. })
            ));
            read(
                &mut app,
                conductor_view(
                    vec![chat_entry(
                        "e2",
                        2,
                        "conductor",
                        "decision",
                        "Cofnięto decyzję d1",
                        Some(json!({ "kind": "decision_undone", "decision_id": "d1" })),
                    )],
                    json!({ "decisions": [decision_view("d1", true, false)] }),
                ),
            );
            let items = conductor(&app).items();
            assert_eq!(items.len(), 2);
            assert_eq!(items[0].undo, Some(UndoState::Undone));
            let entries = conductor(&app).transcript().entries();
            assert!(entries[0]
                .rendered_lines
                .iter()
                .any(|line| line.contains("decision undone")));
            assert!(entries[1].rendered_lines[0].contains("Cofnięto decyzję"));

            // The selection is on the entry of the undo now: nothing to undo there.
            assert_eq!(ch(&mut app, 'u'), Request::None);
            assert!(app.overlay().is_none());
            assert!(note(&app).contains("select"), "{}", note(&app));
        }

        #[test]
        fn a_message_is_not_a_decision_and_says_so() {
            let mut app = tab_app();
            read(
                &mut app,
                conductor_view(
                    vec![chat_entry("m1", 1, "conductor", "message", "Cześć", None)],
                    json!({}),
                ),
            );
            ch(&mut app, 'u');
            assert!(app.overlay().is_none());
            assert!(note(&app).contains("that can be undone"), "{}", note(&app));
        }

        #[test]
        fn a_decision_the_server_says_cannot_be_undone_is_not_offered() {
            let mut app = tab_app();
            read(
                &mut app,
                conductor_view(
                    vec![decision_entry("e1", 1, "d1")],
                    json!({ "decisions": [decision_view("d1", false, false)] }),
                ),
            );
            assert_eq!(conductor(&app).items()[0].undo, None);
            ch(&mut app, 'u');
            assert!(app.overlay().is_none());
        }

        #[test]
        fn a_refused_undo_says_why_on_the_bar() {
            let mut app = with_decision();
            for (cursor, kind) in [
                (
                    "d",
                    TaskEventKind::OperatorCommandQueued {
                        command_id: "command-1".to_string(),
                        command: OperatorCommand::UndoDecision {
                            decision_id: "d1".to_string(),
                        },
                        requested_by: OwnerRef::new("local"),
                    },
                ),
                (
                    "e",
                    TaskEventKind::OperatorCommandResolved {
                        command_id: "command-1".to_string(),
                        status: narsor_engine::orchestration::OperatorCommandStatus::Rejected,
                        detail: Some("a later step already ran".to_string()),
                    },
                ),
            ] {
                let sequence = if cursor == "d" { 2 } else { 3 };
                app.on_stream(event(cursor, "a", sequence, RunnerState::Running, kind));
            }
            let text = note(&app);
            assert!(
                text.contains("undo of the conductor decision rejected by the runner"),
                "{text}"
            );
            assert!(text.contains("a later step already ran"), "{text}");
            assert_eq!(app.notifier().latest().unwrap().severity, Severity::Error);
            let revision = revision(&app);
            assert!(
                conductor(&app).needs_read(revision, Instant::now()),
                "the tab is due for a read"
            );
        }
    }

    // -- proposals live in the panel --------------------------------------------

    mod proposals {
        use super::*;

        fn proposal_view() -> ConductorView {
            conductor_view(
                vec![chat_entry(
                    "p1",
                    2,
                    "conductor",
                    "proposal",
                    "Uruchom krok od nowa",
                    None,
                )],
                json!({
                    "proposals": [{
                        "proposal_id": "p1",
                        "text": "Uruchom krok od nowa",
                        "at": "2026-10-09T12:00:00Z",
                        "record": {
                            "episode": "ep-x",
                            "state_id": "test",
                            "proposal": { "kind": "retry", "summary": "Uruchom krok od nowa", "text": "z nowszym toolchainem" },
                            "confidence": "high",
                            "rationale": "Błąd wygląda na przejściowy."
                        },
                        "in_reply_to": "m1",
                        "state": "pending"
                    }]
                }),
            )
        }

        fn waiting_app() -> TaskApp {
            let mut app = app();
            app.load(listing(
                vec![titled(
                    waiting_on(
                        running("a", 1),
                        AttentionKind::ConductorProposal,
                        "p1",
                        Some("test"),
                    ),
                    "NAR-12",
                )],
                "c",
            ));
            ch(&mut app, ' ');
            press(&mut app, KeyCode::Enter);
            assert!(app.panel_focused());
            app.detail_mut().set_tab(DetailTab::Conductor);
            app
        }

        #[test]
        fn a_proposal_from_the_chat_is_answered_on_progress_not_in_the_tab() {
            let mut app = waiting_app();
            read(&mut app, proposal_view());
            let text = screen(&mut app, 120, 40);
            assert!(
                text.contains("? The conductor waits for your decision on its proposal"),
                "the waiting line: {text}"
            );
            assert!(text.contains("answer on Progress"), "{text}");
            assert!(!text.contains("Conductor proposal"), "no panel: {text}");
            assert!(!text.contains("conductor proposes:"), "no panel: {text}");
            assert!(text.contains("Uruchom krok od nowa"), "the chat: {text}");
            assert!(
                text.contains("(proposal: waits for you — answer on Progress)"),
                "the tab says where it is answered: {text}"
            );
            assert!(!app.panel_focused(), "the panel has no keys on Conductor");
            assert_eq!(press(&mut app, KeyCode::Enter), Request::None);

            app.detail_mut().set_tab(DetailTab::Progress);
            assert!(app.panel_focused(), "the panel keeps its focus on Progress");
            let answer = match press(&mut app, KeyCode::Enter) {
                Request::Answer(answer) => *answer,
                other => panic!("an answer was expected, got {other:?}"),
            };
            assert_eq!(
                answer.submit,
                Submit::Operator(OperatorCommand::ConfirmProposal {
                    proposal_id: "p1".to_string()
                })
            );
            ch(&mut app, '3');
            let reject = match press(&mut app, KeyCode::Enter) {
                Request::Answer(answer) => *answer,
                other => panic!("an answer was expected, got {other:?}"),
            };
            assert_eq!(
                reject.submit,
                Submit::Operator(OperatorCommand::RejectProposal {
                    proposal_id: "p1".to_string()
                })
            );
        }

        #[test]
        fn one_read_serves_the_tab_and_the_panel() {
            let mut app = waiting_app();
            let revision = revision(&app);
            assert!(conductor(&app).needs_read(revision, Instant::now()));
            read(&mut app, proposal_view());
            assert!(!conductor(&app).needs_read(revision, Instant::now()));
            let panel = app.detail().view("a").unwrap().waiting();
            assert!(
                !panel.needs_conductor(revision),
                "the panel did not need a second read"
            );
        }

        #[test]
        fn a_settled_proposal_says_so_in_the_tab() {
            let mut app = tab_app();
            let mut view = proposal_view();
            view.proposals[0].state = narsor_protocol::controller::ProposalState::Executed;
            read(&mut app, view);
            assert!(screen(&mut app, 120, 30).contains("(proposal: executed)"));
        }
    }

    // -- no conductor, nothing to read -------------------------------------------

    mod unavailable {
        use super::*;

        fn app_of(task: TaskSummary) -> TaskApp {
            let mut app = app();
            app.load(listing(vec![titled(task, "NAR-12")], "c"));
            press(&mut app, KeyCode::Enter);
            app.detail_mut().set_tab(DetailTab::Conductor);
            app
        }

        #[test]
        fn a_task_whose_runner_has_no_conductor_shows_why_and_has_no_box() {
            let mut app = app_of(without_conductor(
                running("a", 1),
                "brak harnessu dyrygenta",
            ));
            let text = screen(&mut app, 120, 30);
            assert!(
                text.contains("conductor unavailable: brak harnessu dyrygenta"),
                "{text}"
            );
            assert!(
                !text.contains("Tab write"),
                "no box, no hint for it: {text}"
            );
            press(&mut app, KeyCode::Tab);
            assert!(!conductor(&app).is_typing());
            assert!(
                note(&app).contains("brak harnessu dyrygenta"),
                "{}",
                note(&app)
            );
        }

        #[test]
        fn a_view_that_says_there_is_none_wins_and_its_history_stays_readable() {
            let mut app = tab_app();
            let mut view = conductor_view(
                vec![chat_entry(
                    "m1",
                    1,
                    "conductor",
                    "message",
                    "Stara odpowiedź",
                    None,
                )],
                json!({}),
            );
            view.available = false;
            view.unavailable_reason = Some("the runner is not running".to_string());
            read(&mut app, view);
            let text = screen(&mut app, 120, 30);
            assert!(
                text.contains("conductor unavailable: the runner is not running"),
                "{text}"
            );
            assert!(text.contains("Stara odpowiedź"), "{text}");
            press(&mut app, KeyCode::Tab);
            assert!(!conductor(&app).is_typing());
        }

        #[test]
        fn a_remote_task_without_a_runner_says_so_with_the_servers_words() {
            let mut app = tab_app();
            read_response(
                &mut app,
                Ok(
                    narsor::controller_protocol::ConductorReadResponse::Unavailable {
                        reason: ConversationUnavailableReason::NotStarted,
                        message: "zadanie nie ma żywego runnera".to_string(),
                    },
                ),
            );
            let text = screen(&mut app, 120, 30);
            assert!(text.contains("zadanie nie ma żywego runnera"), "{text}");
            press(&mut app, KeyCode::Tab);
            assert!(!conductor(&app).is_typing());
        }

        #[test]
        fn the_tab_has_no_step_profile_even_when_an_older_server_sends_one() {
            let mut app = tab_app();
            read(
                &mut app,
                conductor_view(
                    vec![],
                    json!({
                        "profile": [{
                            "step_id": "work",
                            "model": "opus",
                            "effort": "high",
                            "rationale": "duża zmiana"
                        }]
                    }),
                ),
            );

            let text = screen(&mut app, 120, 30);

            assert!(text.contains("claude-code"), "the tab renders: {text}");
            assert!(!text.contains("profil work"), "{text}");
            assert!(!text.contains("duża zmiana"), "{text}");
        }

        #[test]
        fn a_503_with_a_reason_is_a_message_in_the_tab_and_not_a_lost_connection() {
            let mut app = tab_app();
            read_response(
                &mut app,
                Err(ClientError::Degraded {
                    code: "runner_timeout".to_string(),
                    message: "runner nie odpowiedział na czas".to_string(),
                    retry_after: None,
                }),
            );
            let text = screen(&mut app, 120, 30);
            assert!(
                text.contains("could not load the conductor (runner nie odpowiedział na czas)"),
                "{text}"
            );
            assert!(
                app.connection().is_live(),
                "the relay missing a deadline says nothing against the connection"
            );
            assert_eq!(
                conductor(&app).failure(),
                Some("runner nie odpowiedział na czas")
            );
        }

        #[test]
        fn a_failed_refresh_keeps_what_was_read() {
            let mut app = tab_app();
            read(
                &mut app,
                conductor_view(
                    vec![chat_entry("m1", 1, "conductor", "message", "Zostaje", None)],
                    json!({}),
                ),
            );
            read_response(
                &mut app,
                Err(ClientError::Degraded {
                    code: "runner_timeout".to_string(),
                    message: "runner nie odpowiedział".to_string(),
                    retry_after: None,
                }),
            );
            let text = screen(&mut app, 120, 30);
            assert!(text.contains("Zostaje"), "{text}");
            assert!(
                text.contains("could not refresh (runner nie odpowiedział)"),
                "{text}"
            );
            press(&mut app, KeyCode::Tab);
            assert!(
                conductor(&app).is_typing(),
                "the conductor is still there to write to"
            );
        }

        #[test]
        fn before_the_first_read_the_tab_says_it_is_reading() {
            let mut app = tab_app();
            assert!(screen(&mut app, 120, 30).contains("loading the conductor"));
        }

        #[test]
        fn the_tab_keys_say_they_belong_to_the_tab_elsewhere() {
            let mut app = tab_app();
            app.detail_mut().set_tab(DetailTab::Progress);
            for key in ['u', 'm'] {
                ch(&mut app, key);
                assert!(
                    note(&app).contains("Conductor tab"),
                    "{key}: {}",
                    note(&app)
                );
                assert!(app.overlay().is_none());
                assert!(app
                    .detail()
                    .view("a")
                    .is_none_or(|view| !view.conductor().is_typing()));
            }
        }
    }

    // -- the harness ----------------------------------------------------------

    mod harness {
        use super::*;

        #[test]
        fn the_tab_names_the_harness_and_has_no_key_to_choose_it() {
            let mut app = tab_app();
            read(&mut app, conductor_view(vec![], json!({})));
            let text = screen(&mut app, 120, 30);
            assert!(text.contains(" · harness claude-code"), "{text}");
            assert!(text.contains("Tab write"), "{text}");
            assert!(!text.contains("C harness"), "{text}");
            // The installation's default is chosen from the view menu only.
            assert_eq!(ch(&mut app, 'C'), Request::None);
        }

        /// A command from before the per-task choice was retired still shows
        /// its verdict.
        #[test]
        fn a_runner_that_has_no_conductor_refuses_and_the_bar_gives_its_reason() {
            let mut app = tab_app();
            for (cursor, sequence, kind) in [
                (
                    "d",
                    2,
                    TaskEventKind::OperatorCommandQueued {
                        command_id: "command-1".to_string(),
                        command: OperatorCommand::SetConductorHarness {
                            harness: "codex".to_string(),
                        },
                        requested_by: OwnerRef::new("local"),
                    },
                ),
                (
                    "e",
                    3,
                    TaskEventKind::OperatorCommandResolved {
                        command_id: "command-1".to_string(),
                        status: narsor_engine::orchestration::OperatorCommandStatus::Rejected,
                        detail: Some("no conductor runs for this task".to_string()),
                    },
                ),
            ] {
                app.on_stream(event(cursor, "a", sequence, RunnerState::Running, kind));
            }
            let text = note(&app);
            assert!(
                text.contains("change of the conductor harness rejected by the runner"),
                "{text}"
            );
            assert!(text.contains("no conductor runs for this task"), "{text}");
        }
    }

    // -- paging ----------------------------------------------------------------

    mod paging {
        use super::*;

        fn page(from: u64, to: u64, more: bool) -> ConductorView {
            conductor_view(
                (from..=to)
                    .map(|sequence| {
                        chat_entry(
                            &format!("m{sequence}"),
                            sequence,
                            "conductor",
                            "message",
                            &format!("wpis {sequence}"),
                            None,
                        )
                    })
                    .collect(),
                json!({ "chat_has_more": more }),
            )
        }

        #[test]
        fn a_history_that_goes_on_is_continued_after_the_last_entry_with_w_and_l_does_nothing() {
            let mut app = tab_app();
            read(&mut app, page(1, 2, true));
            assert!(conductor(&app).has_more());
            assert_eq!(conductor(&app).last_sequence(), 2);
            let revision = revision(&app);
            assert!(!conductor(&app).needs_read(revision, Instant::now()));
            assert!(screen(&mut app, 120, 30).contains("m more entries"));

            ch(&mut app, 'l');
            assert!(!conductor(&app).wants_more(), "l no longer reads on");
            ch(&mut app, 'm');
            assert!(conductor(&app).wants_more());
            assert!(
                conductor(&app).needs_read(revision, Instant::now()),
                "the same revision is read on"
            );

            // The next page overlaps the last entry: it is not shown twice.
            read(&mut app, page(2, 3, false));
            assert_eq!(conductor(&app).items().len(), 3);
            assert_eq!(conductor(&app).last_sequence(), 3);
            assert!(!conductor(&app).has_more());
            assert!(!conductor(&app).wants_more());
            assert!(!screen(&mut app, 120, 30).contains("m more entries"));

            ch(&mut app, 'm');
            assert!(
                note(&app).contains("this is the whole chat"),
                "{}",
                note(&app)
            );
        }

        #[test]
        fn while_the_conductor_owes_an_answer_the_tab_is_read_again_after_a_moment() {
            let mut app = tab_app();
            read(
                &mut app,
                conductor_view(
                    vec![chat_entry("m1", 1, "operator", "message", "Hej", None)],
                    json!({ "unanswered_chat": ["m1"] }),
                ),
            );
            let revision = revision(&app);
            let now = Instant::now();
            assert!(!conductor(&app).needs_read(revision, now));
            assert!(conductor(&app).needs_read(revision, now + Duration::from_secs(3)));
        }

        #[test]
        fn a_refresh_makes_the_tab_due_without_forgetting_the_history() {
            let mut app = tab_app();
            read(&mut app, page(1, 2, false));
            let revision = revision(&app);
            assert!(!conductor(&app).needs_read(revision, Instant::now()));
            app.load(listing(vec![titled(running("a", 1), "NAR-12")], "d"));
            assert!(conductor(&app).needs_read(revision, Instant::now()));
            assert_eq!(conductor(&app).items().len(), 2);
        }
    }

    // -- keys --------------------------------------------------------------------

    #[test]
    fn the_keys_of_the_tab_are_in_the_key_map_and_in_help() {
        assert_eq!(keymap::check_consistency(keymap::BINDINGS), Ok(()));
        for (action, key) in [
            (Action::Compose, "Tab/Shift+Tab"),
            (Action::UndoDecision, "u"),
            (Action::LoadMore, "m"),
        ] {
            assert!(
                keymap::help_content(
                    keymap::Stack::layered(Context::Conductor, Context::Details),
                    Some(keymap::TabKeys::Conductor),
                    false,
                    true,
                )
                .rows()
                .any(|row| row.keys == key && row.actions == [action]),
                "{action:?} is in the help of the Conductor tab"
            );
        }
    }

    // -- chat threads ------------------------------------------------------------

    mod threads {
        use super::*;

        /// The main thread and `t1`, titled "Wydanie", as the view lists them.
        fn threads() -> Value {
            json!([
                { "id": "main", "title": "", "created_at": "2026-10-09T12:00:00Z",
                  "last_activity": "2026-10-09T12:00:00Z" },
                { "id": "t1", "title": "Wydanie", "created_at": "2026-10-09T12:01:00Z",
                  "last_activity": "2026-10-09T12:02:00Z" }
            ])
        }

        /// The rows of the screen, as text.
        fn rows(text: &str) -> Vec<String> {
            text.lines().map(str::to_string).collect()
        }

        #[test]
        fn a_message_on_new_chat_starts_a_thread_and_the_list_selects_it() {
            let mut app = tab_app();
            read(
                &mut app,
                conductor_view(vec![], json!({ "threads": threads() })),
            );
            assert_eq!(conductor(&app).selected_thread(), Some("main"));
            press(&mut app, KeyCode::Left);
            assert_eq!(conductor(&app).selected_thread(), None, "on nowy czat");

            press(&mut app, KeyCode::Tab);
            typed(&mut app, "Plan wydania");
            let request = act(press(&mut app, KeyCode::Enter));

            let ActionSend::Operator(OperatorCommand::ConductorChat {
                text,
                thread_id: Some(id),
                new_thread: true,
            }) = &request.send
            else {
                panic!("a message that starts a thread, got {:?}", request.send);
            };
            assert_eq!(text, "Plan wydania");
            assert!(uuid::Uuid::parse_str(id).is_ok(), "{id}");
            assert!(
                id.len() <= 64
                    && id
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
                "the runner takes the id as a thread id: {id}"
            );
            assert_eq!(conductor(&app).selected_thread(), Some(id.as_str()));
            let screen = screen(&mut app, 120, 30);
            assert!(
                screen.contains("new chat · main · Plan wydania"),
                "{screen}"
            );
            // Not yet taken by the control plane: a retry starts the same
            // thread under the same key.
            let again = act(press(&mut app, KeyCode::Enter));
            assert_eq!(again.send, request.send);
            assert_eq!(again.key, request.key);
            // Not taken yet, so other text still starts that thread, under a
            // key of its own.
            typed(&mut app, " i testy");
            let next = act(press(&mut app, KeyCode::Enter));
            assert_eq!(
                next.send,
                ActionSend::Operator(OperatorCommand::ConductorChat {
                    text: "Plan wydania i testy".to_string(),
                    thread_id: Some(id.clone()),
                    new_thread: true,
                })
            );
            assert_ne!(next.key, request.key);
        }

        /// How a message that starts a thread is refused.
        #[derive(Debug, Clone, Copy)]
        enum Refusal {
            /// The control plane answers `400`.
            ControlPlane,
            /// The control plane queues it; the runner rejects it.
            Runner,
        }

        /// A control plane that answers every operator command as `refusal`
        /// says: with `400 invalid_thread_id`, or queued as `command-1`.
        async fn served_commands(refusal: Refusal) -> std::net::SocketAddr {
            use axum::response::IntoResponse;
            use narsor_protocol::controller::{
                OperatorCommandStatus, OperatorCommandView, SubmitOperatorCommandRequest,
                SubmitOperatorCommandResponse,
            };
            let app = axum::Router::new().route(
                "/control/v1/tasks/a/operator-commands",
                axum::routing::post(
                    move |axum::Json(request): axum::Json<SubmitOperatorCommandRequest>| async move {
                        if let Refusal::ControlPlane = refusal {
                            return (
                                axum::http::StatusCode::BAD_REQUEST,
                                axum::Json(json!({
                                    "code": "invalid_thread_id",
                                    "message": "a chat thread id is 1 to 64 letters",
                                })),
                            )
                                .into_response();
                        }
                        axum::Json(SubmitOperatorCommandResponse {
                            command: OperatorCommandView {
                                command_id: "command-1".to_string(),
                                command: request.command,
                                status: OperatorCommandStatus::Queued,
                                submitted_at: super::super::task_app_support::at(),
                                updated_at: super::super::task_app_support::at(),
                                detail: None,
                            },
                            replayed: false,
                        })
                        .into_response()
                    },
                ),
            );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            tokio::spawn(async move {
                let _ = axum::serve(listener, app).await;
            });
            address
        }

        #[tokio::test]
        async fn a_refused_new_chat_goes_back_to_new_chat_with_its_text_and_starts_a_thread_again()
        {
            for refusal in [Refusal::ControlPlane, Refusal::Runner] {
                let mut app = TaskApp::new(
                    ApiClient::new(served_commands(refusal).await, "token"),
                    "local",
                    None,
                );
                app.load(listing(vec![titled(running("a", 1), "NAR-12")], "c"));
                press(&mut app, KeyCode::Enter);
                app.detail_mut().set_tab(DetailTab::Conductor);
                read(
                    &mut app,
                    conductor_view(vec![], json!({ "threads": threads() })),
                );
                press(&mut app, KeyCode::Left);
                press(&mut app, KeyCode::Tab);
                typed(&mut app, "Plan wydania");
                let start = press(&mut app, KeyCode::Enter);
                let first = act(start.clone()).send;
                app.perform(start).await;

                if let Refusal::Runner = refusal {
                    // Taken: the text left the box, and a message to the
                    // thread no longer starts it.
                    assert_eq!(conductor(&app).draft(), "", "{refusal:?}");
                    typed(&mut app, "x");
                    let ActionSend::Operator(OperatorCommand::ConductorChat { new_thread, .. }) =
                        act(press(&mut app, KeyCode::Enter)).send
                    else {
                        panic!("a chat message");
                    };
                    assert!(!new_thread, "{refusal:?}");
                    press(&mut app, KeyCode::Backspace);
                    app.on_stream(event(
                        "d",
                        "a",
                        2,
                        RunnerState::Running,
                        TaskEventKind::OperatorCommandResolved {
                            command_id: "command-1".to_string(),
                            status: narsor_protocol::controller::OperatorCommandStatus::Rejected,
                            detail: Some("the thread could not be started".to_string()),
                        },
                    ));
                }

                assert_eq!(conductor(&app).selected_thread(), None, "{refusal:?}");
                assert_eq!(conductor(&app).draft(), "Plan wydania", "{refusal:?}");
                let screen = screen(&mut app, 120, 30);
                assert!(
                    screen.contains("new chat · main · Wydanie"),
                    "{refusal:?}: the refused thread is off the list: {screen}"
                );
                let ActionSend::Operator(OperatorCommand::ConductorChat {
                    thread_id: Some(id),
                    new_thread: true,
                    ..
                }) = act(press(&mut app, KeyCode::Enter)).send
                else {
                    panic!("{refusal:?}: the message starts a thread again");
                };
                let ActionSend::Operator(OperatorCommand::ConductorChat {
                    thread_id: Some(refused),
                    ..
                }) = first
                else {
                    panic!("a message that starts a thread");
                };
                assert_ne!(
                    id, refused,
                    "{refusal:?}: a new thread, not the refused one"
                );
            }
        }

        #[test]
        fn the_chat_list_sits_right_under_the_tab_rule() {
            let mut app = tab_app();
            read(
                &mut app,
                conductor_view(vec![], json!({ "threads": threads() })),
            );
            let rows = rows(&screen(&mut app, 120, 30));
            let list = rows
                .iter()
                .position(|row| row.contains("new chat"))
                .expect("the chat list");
            assert!(
                rows[list].contains("new chat · main · Wydanie"),
                "{}",
                rows[list]
            );
            assert!(
                rows[list - 2].contains("Conductor") && rows[list - 2].contains("Progress"),
                "the tab names two rows up: {rows:#?}"
            );
            assert!(
                rows[list - 1].contains('━') && !rows[list - 1].contains("nowy"),
                "the tab rule right above: {rows:#?}"
            );
            let main: Vec<char> = rows[list].chars().collect();
            let at = (0..main.len())
                .find(|&x| main[x..].iter().collect::<String>().starts_with("main"))
                .unwrap();
            assert_eq!(
                rows[list + 1].chars().nth(at),
                Some('━'),
                "the selected main thread is marked under it: {rows:#?}"
            );
        }

        #[test]
        fn a_runner_without_threads_has_no_chat_list_and_one_chat() {
            let mut app = tab_app();
            read(
                &mut app,
                conductor_view(
                    vec![chat_entry("m1", 1, "conductor", "message", "Witaj", None)],
                    json!({}),
                ),
            );
            press(&mut app, KeyCode::Left);

            let rows = rows(&screen(&mut app, 120, 30));
            let tab_rule = rows
                .iter()
                .position(|row| row.contains("Conductor") && row.contains("Progress"))
                .expect("the tab names")
                + 1;
            assert!(
                rows[tab_rule + 2].contains("◆ conductor"),
                "no row is kept for a chat list: {rows:#?}"
            );
            assert!(
                rows.iter().all(|row| !row.contains("new chat")),
                "{rows:#?}"
            );
            assert!(rows.iter().any(|row| row.contains("Witaj")), "{rows:#?}");
            press(&mut app, KeyCode::Tab);
            typed(&mut app, "Hej");
            assert_eq!(
                sent_command(press(&mut app, KeyCode::Enter)),
                OperatorCommand::ConductorChat {
                    text: "Hej".to_string(),
                    thread_id: None,
                    new_thread: false,
                }
            );
        }

        /// A control plane that answers the conductor's read with the history
        /// of the thread asked for: the main thread when none is named.
        async fn served_threads() -> std::net::SocketAddr {
            let app = axum::Router::new().route(
                "/control/v1/tasks/a/conductor",
                axum::routing::get(
                    |axum::extract::Query(query): axum::extract::Query<
                        std::collections::HashMap<String, String>,
                    >| async move {
                        let entry = match query.get("thread").map(String::as_str) {
                            None | Some("main") => chat_entry(
                                "m1",
                                1,
                                "conductor",
                                "message",
                                "Wpis głównego wątku",
                                None,
                            ),
                            Some(thread) => {
                                let mut entry = chat_entry(
                                    "m2",
                                    2,
                                    "conductor",
                                    "message",
                                    &format!("Wpis wątku {thread}"),
                                    None,
                                );
                                entry["thread_id"] = json!(thread);
                                entry
                            }
                        };
                        axum::Json(ConductorReadResponse::Available {
                            conductor: Box::new(conductor_view(
                                vec![entry],
                                json!({ "threads": threads() }),
                            )),
                            source: ExecutionEventsSource::Runner,
                        })
                    },
                ),
            );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            tokio::spawn(async move {
                let _ = axum::serve(listener, app).await;
            });
            address
        }

        #[tokio::test]
        async fn switching_chats_shows_each_threads_own_history() {
            let mut app = TaskApp::new(
                ApiClient::new(served_threads().await, "token"),
                "local",
                None,
            );
            app.load(listing(vec![titled(running("a", 1), "NAR-12")], "c"));
            press(&mut app, KeyCode::Enter);
            app.detail_mut().set_tab(DetailTab::Conductor);
            app.sync_detail().await;
            let shown = screen(&mut app, 120, 30);
            assert!(shown.contains("Wpis głównego wątku"), "{shown}");

            press(&mut app, KeyCode::Right);
            app.sync_detail().await;
            let shown = screen(&mut app, 120, 30);
            assert!(shown.contains("Wpis wątku t1"), "{shown}");
            assert!(!shown.contains("Wpis głównego wątku"), "{shown}");

            press(&mut app, KeyCode::Left);
            app.sync_detail().await;
            let shown = screen(&mut app, 120, 30);
            assert!(shown.contains("Wpis głównego wątku"), "{shown}");
            assert!(!shown.contains("Wpis wątku t1"), "{shown}");
        }
    }

    // -- against a served control plane -------------------------------------------
}

/// U13: the new-task form, the history and the repositories.
mod task_app_create {

    use std::time::Instant;

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use serde_json::json;

    use narsor::api::{ApiClient, ClientError};
    use narsor::tui::keymap::{self, Context};
    use narsor::tui::task_app::list::PendingState;
    use narsor::tui::task_app::new_task::{DRAFT_KEY, RETRY_AFTER, TICKET_FIELD, TITLE_FIELD};
    use narsor::tui::task_app::notify::Severity;
    use narsor::tui::task_app::view_menu::MenuItem;
    use narsor::tui::task_app::{DetailTab, MainView, Request, TaskApp, ViewKind};
    use narsor_engine::controller_protocol::{
        RepositoryListResponse, TaskSummary, WorkflowListResponse,
    };
    use narsor_engine::domain::ParamType;

    use super::task_app_support::{
        archived, archived_step, archived_timeline, capabilities, catalogue, catalogue_workflow,
        listing, queued, registry, repository, titled, with_owner_folder, with_workspaces,
        workflow_input, workspace,
    };
    use narsor_protocol::controller::WorkspaceRequest;

    fn offline_client() -> ApiClient {
        ApiClient::new("127.0.0.1:9".parse().unwrap(), "token")
    }

    /// An application with a live connection to nothing: what it is handed is
    /// all it knows.
    fn app_with(tasks: Vec<TaskSummary>) -> TaskApp {
        let mut app = TaskApp::new(offline_client(), "local", None);
        app.set_capabilities(capabilities(true));
        app.load(listing(tasks, "c"));
        app
    }

    /// One key. An `Enter` that asks for the confirmation of a send is
    /// answered with the `Enter` of the window, so a test that says "Enter
    /// sends" still reads so; the window itself is tested with `on_key`.
    fn press(app: &mut TaskApp, code: KeyCode) -> Request {
        let request = app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
        if code == KeyCode::Enter && request == Request::None && app.form_confirming() {
            return app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        }
        request
    }

    fn ch(app: &mut TaskApp, character: char) -> Request {
        press(app, KeyCode::Char(character))
    }

    /// `Alt+digit`: the view at that place of the view menu.
    fn alt(app: &mut TaskApp, digit: char) -> Request {
        app.on_key(KeyEvent::new(KeyCode::Char(digit), KeyModifiers::ALT))
    }

    fn typed(app: &mut TaskApp, text: &str) {
        for character in text.chars() {
            ch(app, character);
        }
    }

    fn note(app: &TaskApp) -> String {
        app.notifier()
            .latest()
            .map(|note| note.text.clone())
            .unwrap_or_default()
    }

    fn workflows() -> WorkflowListResponse {
        catalogue(vec![
            with_workspaces(
                catalogue_workflow(
                    "implement-feature",
                    "Pełny cykl: plan, implementacja, review, testy i PR.",
                    vec![
                        workflow_input(
                            "ticket_id",
                            ParamType::String,
                            true,
                            Some("numer zgłoszenia"),
                        ),
                        workflow_input(
                            "attempts",
                            ParamType::Integer,
                            false,
                            Some("ile razy ponawiać"),
                        ),
                        workflow_input("dry_run", ParamType::Boolean, false, None),
                    ],
                ),
                vec![workspace("target_repo", None)],
            ),
            catalogue_workflow(
                "fix-bug",
                "Poprawka błędu.",
                vec![workflow_input("ticket_id", ParamType::String, true, None)],
            ),
        ])
    }

    fn narsor_registry() -> RepositoryListResponse {
        registry(vec![
            repository("docs", "git@github.com:acme/docs.git"),
            repository("narsor", "git@github.com:acme/narsor.git"),
        ])
    }

    /// `n`, with the answers of the server given by hand.
    fn open_form(app: &mut TaskApp) {
        assert_eq!(ch(app, 'N'), Request::OpenNewTask);
        app.open_new_task(workflows(), narsor_registry());
        assert_eq!(app.view_kind(), ViewKind::NewTask);
    }

    fn chooser_item<'a>(app: &'a TaskApp, label: &str) -> &'a narsor::tui::chooser::ChooserItem {
        app.new_task_form()
            .expect("the form is open")
            .chooser()
            .items()
            .iter()
            .find(|item| item.label == label)
            .unwrap_or_else(|| panic!("{label} is not in the form"))
    }

    /// Types the workflow's `ticket_id`. The form opens on its own ticket;
    /// `ticket_id` is the fifth field, after the title, the repository and its
    /// branch.
    fn fill_ticket(app: &mut TaskApp, ticket: &str) {
        press(app, KeyCode::Enter);
        for _ in 0..4 {
            press(app, KeyCode::Down);
        }
        typed(app, ticket);
    }

    fn enter_until_send(app: &mut TaskApp) -> Request {
        for _ in 0..8 {
            let request = press(app, KeyCode::Enter);
            if request != Request::None {
                return request;
            }
        }
        Request::None
    }

    fn field_value(app: &TaskApp, label: &str, field: &str) -> String {
        let chooser = app.new_task_form().unwrap().chooser();
        let index = chooser
            .items()
            .iter()
            .position(|item| item.label == label)
            .unwrap();
        chooser
            .fields_of(index)
            .iter()
            .find(|candidate| candidate.name == field)
            .unwrap_or_else(|| panic!("{field} is not a field of {label}"))
            .value()
            .to_string()
    }

    fn screen(app: &mut TaskApp, width: u16, height: u16) -> String {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| {
                narsor::tui::task_app::layout::render(
                    frame,
                    app,
                    &narsor::tui::style::Styles::new(false),
                    Instant::now(),
                )
            })
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        buffer
            .content()
            .chunks(usize::from(width))
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn rows(app: &TaskApp) -> Vec<(char, String, String)> {
        app.list()
            .rows()
            .into_iter()
            .map(|row| (row.icon.glyph(), row.title, row.label))
            .collect()
    }

    // -- the form -------------------------------------------------------------

    mod the_form {
        use super::*;

        #[test]
        fn n_opens_the_catalogue_with_the_path_last_and_leaves_the_list_alone() {
            let mut app = app_with(vec![
                titled(queued("a", 1), "NAR-1"),
                titled(queued("b", 2), "NAR-2"),
            ]);
            let before = rows(&app);
            open_form(&mut app);
            let labels: Vec<&str> = app
                .new_task_form()
                .unwrap()
                .chooser()
                .items()
                .iter()
                .map(|item| item.label.as_str())
                .collect();
            assert_eq!(labels, ["implement-feature", "fix-bug"]);
            assert_eq!(rows(&app), before, "the list is not touched");
            assert_eq!(app.list().selected_id(), Some("a"));
            assert!(chooser_item(&app, "implement-feature")
                .description
                .contains("Pełny cykl"));
        }

        #[test]
        fn the_fields_are_the_inputs_of_the_highlighted_workflow_with_their_descriptions() {
            let mut app = app_with(vec![]);
            open_form(&mut app);
            let item = chooser_item(&app, "implement-feature");
            let names: Vec<&str> = item
                .fields
                .iter()
                .map(|field| field.name.as_str())
                .collect();
            assert_eq!(
                names,
                [
                    TICKET_FIELD,
                    TITLE_FIELD,
                    "target_repo · repository",
                    "target_repo · branch",
                    "ticket_id",
                    "attempts",
                    "dry_run",
                ]
            );
            assert!(item.fields[4].required);
            assert_eq!(
                item.fields[4].description.as_deref(),
                Some("numer zgłoszenia")
            );
            assert!(!item.fields[5].required);
            assert_eq!(
                item.fields[5].description.as_deref(),
                Some("integer · ile razy ponawiać")
            );
        }

        /// The names of the fields of a workflow with `inputs`, as the form
        /// of a new task lists them.
        fn field_names(
            inputs: Vec<narsor_engine::controller_protocol::WorkflowInputView>,
            workspaces: &[&str],
        ) -> Vec<String> {
            let mut app = app_with(vec![]);
            ch(&mut app, 'N');
            let workspaces = workspaces
                .iter()
                .map(|name| workspace(name, None))
                .collect();
            app.open_new_task(
                catalogue(vec![with_workspaces(
                    catalogue_workflow("flow", "Opis.", inputs),
                    workspaces,
                )]),
                narsor_registry(),
            );
            chooser_item(&app, "flow")
                .fields
                .iter()
                .map(|field| field.name.clone())
                .collect()
        }

        #[test]
        fn the_main_text_field_is_last_and_the_workspaces_follow_the_title_in_file_order() {
            let names = field_names(
                vec![
                    workflow_input("prompt", ParamType::Text, true, None),
                    workflow_input("dry_run", ParamType::Boolean, false, None),
                ],
                &["code", "docs"],
            );
            assert_eq!(
                names,
                [
                    "Ticket",
                    "Title",
                    "code · repository",
                    "code · branch",
                    "docs · repository",
                    "docs · branch",
                    "dry_run",
                    "prompt"
                ]
            );
        }

        #[test]
        fn a_workflow_without_a_repository_or_a_text_field_leaves_no_gap() {
            assert_eq!(
                field_names(
                    vec![
                        workflow_input("dry_run", ParamType::Boolean, false, None),
                        workflow_input("prompt", ParamType::Text, false, None),
                    ],
                    &[],
                ),
                ["Ticket", "Title", "dry_run", "prompt"]
            );
            assert_eq!(
                field_names(
                    vec![workflow_input("count", ParamType::Integer, false, None)],
                    &["repository"],
                ),
                [
                    "Ticket",
                    "Title",
                    "repository · repository",
                    "repository · branch",
                    "count"
                ]
            );
        }

        #[test]
        fn the_required_text_field_is_the_main_one_and_ticket_id_is_an_ordinary_input() {
            assert_eq!(
                field_names(
                    vec![
                        workflow_input("notes", ParamType::Text, false, None),
                        workflow_input("prompt", ParamType::Text, true, None),
                        workflow_input("ticket_id", ParamType::String, false, None),
                    ],
                    &[],
                ),
                ["Ticket", "Title", "notes", "ticket_id", "prompt"]
            );
        }

        #[test]
        fn the_ticket_takes_fifteen_characters_and_the_title_fifty() {
            let mut app = app_with(vec![]);
            open_form(&mut app);
            press(&mut app, KeyCode::Enter);
            typed(&mut app, &"ą".repeat(20));
            assert_eq!(
                field_value(&app, "implement-feature", TICKET_FIELD),
                "ą".repeat(15)
            );
            press(&mut app, KeyCode::Down);
            typed(&mut app, &"b".repeat(80));
            assert_eq!(
                field_value(&app, "implement-feature", TITLE_FIELD),
                "b".repeat(50)
            );
            assert_eq!(narsor_protocol::display::GENERATED_TITLE_MAX_CHARS, 50);
            assert_eq!(
                narsor_engine::domain::GENERATED_TITLE_MAX_CHARS,
                narsor_protocol::display::GENERATED_TITLE_MAX_CHARS
            );
        }

        #[test]
        fn a_workflow_input_named_like_the_ticket_has_no_limit() {
            let mut app = app_with(vec![]);
            open_form(&mut app);
            press(&mut app, KeyCode::Enter);
            for _ in 0..4 {
                press(&mut app, KeyCode::Down);
            }
            typed(&mut app, &"x".repeat(40));
            assert_eq!(
                field_value(&app, "implement-feature", "ticket_id").len(),
                40
            );
        }

        #[test]
        fn a_boolean_is_a_choice_that_starts_on_false_and_a_repository_offers_the_registered_ones()
        {
            let mut app = app_with(vec![]);
            open_form(&mut app);
            let item = chooser_item(&app, "implement-feature");
            assert_eq!(
                item.fields[6].kind,
                narsor::tui::chooser::FieldKind::Select(vec!["true".into(), "false".into()])
            );
            assert_eq!(item.fields[6].value(), "false");
            assert_eq!(
                item.fields[2].kind,
                narsor::tui::chooser::FieldKind::Select(vec!["docs".into(), "narsor".into()])
            );
            let offered: Vec<&str> = app
                .new_task_form()
                .unwrap()
                .repositories()
                .iter()
                .map(|repository| repository.id.as_str())
                .collect();
            assert_eq!(offered, ["docs", "narsor"]);
        }

        #[test]
        fn a_repository_is_a_free_line_while_none_is_registered() {
            let mut app = app_with(vec![]);
            ch(&mut app, 'N');
            app.open_new_task(workflows(), registry(vec![]));
            let item = chooser_item(&app, "implement-feature");
            assert!(matches!(
                item.fields[2].kind,
                narsor::tui::chooser::FieldKind::Text { .. }
            ));
            assert!(
                matches!(
                    item.fields[3].kind,
                    narsor::tui::chooser::FieldKind::Suggest(_)
                ),
                "a typed repository still has a branch field"
            );
        }

        #[test]
        fn a_missing_required_input_is_an_error_at_the_field_and_nothing_is_sent() {
            let mut app = app_with(vec![]);
            open_form(&mut app);
            assert_eq!(enter_until_send(&mut app), Request::None);
            for _ in 0..4 {
                assert_eq!(press(&mut app, KeyCode::Enter), Request::None);
            }
            let item = chooser_item(&app, "implement-feature");
            assert!(
                item.fields[4]
                    .error()
                    .is_some_and(|error| error.contains("ticket_id")),
                "{:?}",
                item.fields[4].error()
            );
            assert_eq!(app.view_kind(), ViewKind::NewTask);
            assert!(app.outgoing().is_empty());
        }

        #[test]
        fn a_wrong_integer_is_an_error_at_the_field_and_nothing_is_sent() {
            let mut app = app_with(vec![]);
            open_form(&mut app);
            fill_ticket(&mut app, "NAR-18");
            press(&mut app, KeyCode::Down);
            typed(&mut app, "1-2");
            assert_eq!(enter_until_send(&mut app), Request::None);
            let item = chooser_item(&app, "implement-feature");
            assert!(
                item.fields[5]
                    .error()
                    .is_some_and(|error| error.contains("attempts") && error.contains("integer")),
                "{:?}",
                item.fields[5].error()
            );
            assert!(item.fields[4].error().is_none());
            assert_eq!(app.view_kind(), ViewKind::NewTask);
            assert!(app.outgoing().is_empty());
            assert!(app.list().pending().is_empty());
        }

        #[test]
        fn going_back_to_the_list_and_into_the_workflow_again_keeps_what_was_typed() {
            let mut app = app_with(vec![titled(queued("a", 1), "NAR-1")]);
            open_form(&mut app);
            fill_ticket(&mut app, "NAR-18");
            // `Shift+Tab` returns to the adjacent panel and preserves the form.
            press(&mut app, KeyCode::BackTab);
            assert_eq!(app.view_kind(), ViewKind::NewTask);
            assert_eq!(app.focus(), narsor::tui::task_app::Focus::List);
            assert_eq!(
                field_value(&app, "implement-feature", "ticket_id"),
                "NAR-18"
            );
            press(&mut app, KeyCode::Tab);
            assert_eq!(
                app.new_task_form().unwrap().chooser().focus(),
                narsor::tui::chooser::ChooserFocus::Fields,
                "Enter on a workflow goes into its fields"
            );
            assert_eq!(
                field_value(&app, "implement-feature", "ticket_id"),
                "NAR-18"
            );
        }

        #[test]
        fn arrows_walk_fields_and_tab_leaves_the_form_for_the_list_and_stays_there() {
            let mut app = app_with(vec![titled(queued("a", 1), "NAR-1")]);
            open_form(&mut app);
            fill_ticket(&mut app, "NAR-18");
            press(&mut app, KeyCode::Down);
            typed(&mut app, "1-2");
            assert_eq!(field_value(&app, "implement-feature", "attempts"), "1-2");
            press(&mut app, KeyCode::Tab);
            assert_eq!(app.focus(), narsor::tui::task_app::Focus::List);
            assert_eq!(field_value(&app, "implement-feature", "attempts"), "1-2");
            press(&mut app, KeyCode::Tab);
            assert_eq!(
                app.focus(),
                narsor::tui::task_app::Focus::List,
                "the list has no Tab"
            );
        }

        #[test]
        fn esc_gives_the_selected_task_back_and_the_next_n_brings_the_data_back() {
            let mut app = app_with(vec![
                titled(queued("a", 1), "NAR-1"),
                titled(queued("b", 2), "NAR-2"),
            ]);
            press(&mut app, KeyCode::Home);
            open_form(&mut app);
            fill_ticket(&mut app, "NAR-18");
            assert!(app.detail().has_drafts(), "typed data is an unsent draft");
            assert!(app
                .detail()
                .draft(DRAFT_KEY)
                .is_some_and(|text| text.contains("NAR-18")));

            assert_eq!(
                press(&mut app, KeyCode::Esc),
                Request::None,
                "from a field Esc goes back to the list of workflows"
            );
            assert_eq!(app.view_kind(), ViewKind::NewTask);
            assert_eq!(press(&mut app, KeyCode::Esc), Request::None);
            assert_eq!(app.view_kind(), ViewKind::Tasks);
            assert_eq!(
                app.list().selected_id(),
                Some("a"),
                "the task selected before is back"
            );
            assert!(app.remembered_new_task().is_some());

            // `q` asks before throwing the data away, and Esc keeps it.
            ch(&mut app, 'q');
            assert!(!app.should_quit());
            let asked = screen(&mut app, 120, 30);
            assert!(asked.contains("The unsent draft will be lost."), "{asked}");
            press(&mut app, KeyCode::Esc);
            assert!(!app.should_quit());

            ch(&mut app, 'N');
            app.open_new_task(workflows(), narsor_registry());
            assert_eq!(
                field_value(&app, "implement-feature", "ticket_id"),
                "NAR-18"
            );
            assert!(
                app.remembered_new_task().is_none(),
                "it is the open form now"
            );
        }

        #[test]
        fn the_form_opens_with_the_focus_on_the_details_and_esc_gives_the_focus_back() {
            let mut app = app_with(vec![titled(queued("a", 1), "NAR-1")]);
            open_form(&mut app);
            assert_eq!(app.focus(), narsor::tui::task_app::Focus::Details);
            press(&mut app, KeyCode::Esc);
            assert_eq!(app.focus(), narsor::tui::task_app::Focus::List);
        }

        #[test]
        fn tab_leaves_the_form_for_the_list_without_losing_a_new_task_draft() {
            let mut app = app_with(vec![titled(queued("a", 1), "NAR-1")]);
            open_form(&mut app);
            fill_ticket(&mut app, "NAR-18");
            press(&mut app, KeyCode::Tab);
            assert_eq!(app.focus(), narsor::tui::task_app::Focus::List);
            assert_eq!(app.view_kind(), ViewKind::NewTask);
            assert_eq!(
                field_value(&app, "implement-feature", "ticket_id"),
                "NAR-18"
            );
            ch(&mut app, 'H');
            assert_eq!(app.view_kind(), ViewKind::NewTask);
            assert_eq!(
                field_value(&app, "implement-feature", "ticket_id"),
                "NAR-18",
                "a list shortcut cannot discard the form"
            );
            press(&mut app, KeyCode::Tab);
            assert_eq!(app.focus(), narsor::tui::task_app::Focus::List);
            assert_eq!(app.view_kind(), ViewKind::NewTask);
            assert_eq!(
                field_value(&app, "implement-feature", "ticket_id"),
                "NAR-18"
            );
        }

        /// The harness chosen from the view menu over the form opens over
        /// the form, and `Esc` while it is read gives the form back: the
        /// draft is not left behind on the bare task list.
        #[test]
        fn harness_from_the_view_menu_over_the_form_gives_the_form_back() {
            use crate::task_app_support::{harness_selection, HARNESSES};
            use narsor::tui::task_app::actions::Overlay;

            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let mut app = app_with(vec![]);
            app.set_harness_selection(harness_selection("claude-code", None, &HARNESSES));
            open_form(&mut app);
            fill_ticket(&mut app, "NAR-18");
            let choose_harness = |app: &mut TaskApp| {
                app.open_view_menu(MenuItem::Harness);
                let request = press(app, KeyCode::Enter);
                assert_eq!(request, Request::OpenHarness);
                request
            };

            let request = choose_harness(&mut app);
            runtime.block_on(app.perform(request));
            assert!(matches!(app.overlay(), Some(Overlay::Harness(_))));
            assert_eq!(
                app.view_kind(),
                ViewKind::NewTask,
                "the chooser is over the form"
            );
            assert_eq!(
                field_value(&app, "implement-feature", "ticket_id"),
                "NAR-18"
            );

            press(&mut app, KeyCode::Esc);
            let request = choose_harness(&mut app);
            runtime.block_on(app.dispatch(request));
            press(&mut app, KeyCode::Esc);
            assert_eq!(
                app.view_kind(),
                ViewKind::NewTask,
                "Esc gives the form back"
            );
            assert_eq!(
                field_value(&app, "implement-feature", "ticket_id"),
                "NAR-18"
            );
        }

        #[test]
        fn keys_in_the_form_are_the_choosers_and_q_is_text_in_a_field() {
            let mut app = app_with(vec![]);
            open_form(&mut app);
            assert_eq!(app.key_context().base, Context::Panel);
            press(&mut app, KeyCode::Enter);
            assert_eq!(app.key_context().base, Context::Form);
            ch(&mut app, 'q');
            assert!(!app.should_quit());
            assert_eq!(field_value(&app, "implement-feature", TICKET_FIELD), "q");
        }

        #[test]
        fn a_closed_catalogue_with_no_answer_says_so_and_opens_nothing() {
            let mut app = app_with(vec![]);
            // Nothing listens where the client points.
            let request = ch(&mut app, 'N');
            assert_eq!(request, Request::OpenNewTask);
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(app.perform(request));
            assert_eq!(app.view_kind(), ViewKind::Tasks);
            assert!(
                note(&app).contains("could not load the workflow catalogue"),
                "{}",
                note(&app)
            );
        }
    }

    // -- sending ---------------------------------------------------------------

    mod sending {
        use super::*;

        fn filled() -> TaskApp {
            let mut app = app_with(vec![
                titled(queued("a", 1), "NAR-1"),
                titled(queued("b", 2), "NAR-2"),
            ]);
            press(&mut app, KeyCode::Home);
            open_form(&mut app);
            fill_ticket(&mut app, "NAR-18");
            press(&mut app, KeyCode::Down);
            typed(&mut app, "3");
            app
        }

        fn submit_filled(app: &mut TaskApp) -> Request {
            super::enter_until_send(app)
        }

        #[test]
        fn enter_makes_the_id_first_and_the_row_goes_last_and_is_selected() {
            let mut app = filled();
            let before = rows(&app);
            let request = super::enter_until_send(&mut app);
            let Request::SendTask(id) = request else {
                panic!("a send was expected");
            };
            assert!(id.starts_with("task-"), "{id}");
            assert_eq!(app.view_kind(), ViewKind::Tasks);
            assert_eq!(app.list().selected_id(), Some(id.as_str()));
            let now = rows(&app);
            assert_eq!(now[..2], before[..], "the rows above are where they were");
            assert_eq!(now.len(), 3);
            assert_eq!(now[2], ('↻', "NAR-18".to_string(), "sending…".to_string()));
            assert!(
                app.detail().has_drafts(),
                "until the server has it, it is unsent"
            );
        }

        #[test]
        fn the_request_carries_the_id_the_version_and_the_typed_inputs() {
            let mut app = filled();
            ch(&mut app, 'x'); // not a field: ignored once the form closed
            let _ = app;
            let mut app = filled();
            let request = super::enter_until_send(&mut app);
            let Request::SendTask(id) = request else {
                panic!("a send was expected");
            };
            let request = &app.outgoing()[0].request;
            assert_eq!(request.task_id.as_deref(), Some(id.as_str()));
            assert_eq!(request.launch.workflow_id, "implement-feature");
            assert_eq!(request.launch.workflow_version, 1);
            assert_eq!(
                request.launch.inputs,
                json!({
                    "ticket_id": "NAR-18",
                    "attempts": 3,
                    "dry_run": false,
                })
            );
            assert_eq!(
                request.launch.workspaces["target_repo"]
                    .repository
                    .as_deref(),
                Some("docs")
            );
        }

        #[test]
        fn the_form_has_optional_ticket_and_title_fields_for_every_workflow() {
            let mut app = app_with(vec![]);
            open_form(&mut app);
            for workflow in ["implement-feature", "fix-bug"] {
                let item = chooser_item(&app, workflow);
                for name in [TICKET_FIELD, TITLE_FIELD] {
                    let field = item.fields.iter().find(|field| field.name == name);
                    assert!(
                        field.is_some_and(|field| !field.required),
                        "{workflow} {name}"
                    );
                }
            }
        }

        #[test]
        fn a_task_made_without_ticket_and_title_sends_neither() {
            let mut app = filled();
            let Request::SendTask(_) = super::enter_until_send(&mut app) else {
                panic!("a send was expected");
            };
            let request = &app.outgoing()[0].request;
            assert_eq!(
                (&request.launch.ticket, &request.launch.title),
                (&None, &None)
            );
        }

        #[test]
        fn the_typed_ticket_and_title_go_to_the_request_as_typed() {
            let mut app = filled();
            // From `attempts`: up past `ticket_id`, the branch, `target_repo`
            // and the title to the ticket.
            for _ in 0..5 {
                press(&mut app, KeyCode::Up);
            }
            typed(&mut app, "  NAR-12 ");
            press(&mut app, KeyCode::Down);
            typed(&mut app, "Zmiana API zamówień");
            let Request::SendTask(_) = super::enter_until_send(&mut app) else {
                panic!("a send was expected");
            };
            let request = &app.outgoing()[0].request;
            assert_eq!(request.launch.ticket.as_deref(), Some("  NAR-12 "));
            assert_eq!(request.launch.title.as_deref(), Some("Zmiana API zamówień"));
            assert_eq!(request.launch.inputs["ticket_id"], json!("NAR-18"));
        }

        #[test]
        fn a_boolean_chosen_with_the_arrow_is_sent_as_a_boolean() {
            let mut app = app_with(vec![]);
            open_form(&mut app);
            fill_ticket(&mut app, "NAR-1");
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Right);
            assert_eq!(field_value(&app, "implement-feature", "dry_run"), "true");
            for _ in 0..5 {
                press(&mut app, KeyCode::Enter);
            }
            let request = &app.outgoing()[0].request;
            assert_eq!(request.launch.inputs["dry_run"], json!(true));
        }

        #[test]
        fn without_a_connection_nothing_is_sent_and_the_form_keeps_what_was_typed() {
            let mut app = TaskApp::new(offline_client(), "local", None);
            app.set_capabilities(capabilities(true));
            open_form(&mut app);
            fill_ticket(&mut app, "NAR-18");
            assert_eq!(submit_filled(&mut app), Request::None);
            assert_eq!(app.view_kind(), ViewKind::NewTask, "the form stays");
            assert_eq!(
                field_value(&app, "implement-feature", "ticket_id"),
                "NAR-18"
            );
            assert_eq!(app.notifier().latest().unwrap().severity, Severity::Warning);
            assert!(app.outgoing().is_empty());
            assert!(app.list().pending().is_empty());
        }

        #[tokio::test]
        async fn a_lost_answer_is_sent_again_with_the_same_id_and_then_stays_unsent() {
            let mut app = filled();
            let Request::SendTask(id) = submit_filled(&mut app) else {
                panic!("a send was expected");
            };
            app.perform(Request::SendTask(id.clone())).await;
            // The first attempt got nothing: the row says it is being sent
            // again, and the request is waiting to go out again.
            assert_eq!(rows(&app)[2].0, '↻');
            assert_eq!(app.list().pending()[0].state, PendingState::Sending);
            assert!(app.next_outgoing_due().is_some());
            assert!(
                note(&app).contains("sending again with the same id"),
                "{}",
                note(&app)
            );
            let first = app.outgoing()[0].clone();

            // Not yet due.
            assert!(!app.retry_outgoing_if_due(Instant::now()).await);
            assert_eq!(app.outgoing()[0].attempts(), 1);

            // Due: the same request goes out and gets nothing again.
            assert!(
                app.retry_outgoing_if_due(Instant::now() + RETRY_AFTER * 2)
                    .await
            );
            assert_eq!(app.outgoing()[0].request, first.request, "the same request");
            assert_eq!(app.outgoing()[0].task_id, id, "under the same id");
            assert_eq!(
                rows(&app)[2],
                ('!', "NAR-18".to_string(), "not sent".to_string())
            );
            assert_eq!(app.list().pending()[0].state, PendingState::NotSent);
            assert!(app.next_outgoing_due().is_none(), "no more by itself");
            assert!(app.detail().has_drafts(), "the data is kept");
            assert_eq!(app.notifier().latest().unwrap().severity, Severity::Error);
        }

        #[test]
        fn r_on_an_unsent_row_sends_it_again_when_the_connection_allows_and_says_why_not_otherwise()
        {
            let mut app = filled();
            let Request::SendTask(id) = submit_filled(&mut app) else {
                panic!("a send was expected");
            };
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                app.perform(Request::SendTask(id.clone())).await;
                app.retry_outgoing_if_due(Instant::now() + RETRY_AFTER * 2)
                    .await;
            });
            assert_eq!(app.list().pending()[0].state, PendingState::NotSent);

            // `r` retries from the task details, on any tab but the
            // conversation (where `r` shows the source): open the row first.
            assert_eq!(ch(&mut app, 'r'), Request::None, "not on the list");
            press(&mut app, KeyCode::Enter);
            ch(&mut app, ']');

            // The connection is down: the reason is on the bar, nothing is sent.
            assert_eq!(ch(&mut app, 'r'), Request::None);
            assert!(!note(&app).is_empty());
            assert_eq!(app.list().pending()[0].state, PendingState::NotSent);

            // It came back.
            app.load(listing(vec![titled(queued("a", 1), "NAR-1")], "d"));
            assert_eq!(
                app.list().selected_id(),
                Some(id.as_str()),
                "the row keeps the selection"
            );
            assert_eq!(ch(&mut app, 'r'), Request::SendTask(id.clone()));
            assert_eq!(app.list().pending()[0].state, PendingState::Sending);
            assert_eq!(app.outgoing()[0].task_id, id);
        }

        #[test]
        fn r_on_a_task_the_server_has_has_nothing_to_send() {
            let mut app = app_with(vec![titled(queued("a", 1), "NAR-1")]);
            press(&mut app, KeyCode::Enter);
            ch(&mut app, ']');
            assert_eq!(ch(&mut app, 'r'), Request::None);
            assert!(
                note(&app).contains("nothing to send again"),
                "{}",
                note(&app)
            );
        }

        #[test]
        fn the_unsent_row_has_details_that_say_where_it_stands() {
            let mut app = filled();
            let Request::SendTask(id) = submit_filled(&mut app) else {
                panic!("a send was expected");
            };
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                app.perform(Request::SendTask(id.clone())).await;
                app.retry_outgoing_if_due(Instant::now() + RETRY_AFTER * 2)
                    .await;
            });
            let screen = screen(&mut app, 120, 30);
            for expected in [
                "! not sent",
                &id,
                "The data was kept",
                "implement-feature",
                "ticket_id = NAR-18",
                "attempts = 3",
            ] {
                assert!(screen.contains(expected), "{expected}:\n{screen}");
            }
        }

        #[test]
        fn what_the_server_lists_is_no_longer_waiting_to_be_confirmed() {
            let mut app = filled();
            let Request::SendTask(id) = submit_filled(&mut app) else {
                panic!("a send was expected");
            };
            // The answer was lost, but the task is there when the list is read.
            app.load(listing(
                vec![
                    titled(queued("a", 1), "NAR-1"),
                    titled(queued("b", 2), "NAR-2"),
                    titled(queued(&id, 3), "NAR-18"),
                ],
                "d",
            ));
            assert!(app.list().pending().is_empty());
            assert!(app.outgoing().is_empty(), "nothing is left to send again");
            assert!(!app.detail().has_drafts(), "and nothing is unsent");
            assert_eq!(rows(&app).len(), 3);
            assert_eq!(app.list().selected_id(), Some(id.as_str()));
            assert_eq!(rows(&app)[2].0, '◷');
        }

        #[test]
        fn the_pending_row_can_be_moved_over_and_the_selection_stays_on_it() {
            let mut app = filled();
            let Request::SendTask(id) = submit_filled(&mut app) else {
                panic!("a send was expected");
            };
            press(&mut app, KeyCode::Up);
            assert_eq!(app.list().selected_id(), Some("b"));
            press(&mut app, KeyCode::Down);
            assert_eq!(app.list().selected_id(), Some(id.as_str()));
            press(&mut app, KeyCode::End);
            assert_eq!(app.list().selected_id(), Some(id.as_str()));
        }
    }

    // -- the history -----------------------------------------------------------

    mod history {
        use super::*;

        fn opened() -> TaskApp {
            let mut app = app_with(vec![titled(queued("a", 1), "NAR-1")]);
            assert_eq!(alt(&mut app, '2'), Request::SwitchView(MainView::History));
            app.open_history(listing(
                vec![archived("old", "NAR-9", 5), archived("older", "NAR-8", 1)],
                "c",
            ));
            assert_eq!(app.view_kind(), ViewKind::History);
            app
        }

        fn titles(app: &TaskApp) -> Vec<String> {
            app.history()
                .unwrap()
                .rows()
                .into_iter()
                .map(|row| row.name)
                .collect()
        }

        #[test]
        fn it_lists_archived_tasks_newest_first() {
            let app = opened();
            assert_eq!(titles(&app), ["NAR-9", "NAR-8"]);
            assert_eq!(app.history().unwrap().selected(), 0);
        }

        #[test]
        fn an_archived_task_shows_its_kept_run_and_keeps_only_przebieg_and_info() {
            let mut app = opened();
            app.on_history_timeline(
                "old",
                Ok(archived_timeline(
                    "old",
                    vec![archived_step("plan", "claude", "opus", 0.4)],
                )),
            );
            press(&mut app, KeyCode::Enter);
            assert_eq!(app.key_context().base, Context::HistoryDetails);
            for (tab, expected) in [(DetailTab::Progress, "plan #1"), (DetailTab::Info, "Info")] {
                while app.history().unwrap().tab() != tab {
                    press(&mut app, KeyCode::Char(']'));
                }
                let screen = screen(&mut app, 130, 30);
                assert!(screen.contains(expected), "{tab:?}:\n{screen}");
                for removed in ["Conversation", "Events", "Conductor", "State"] {
                    assert!(!screen.contains(removed), "{removed}:\n{screen}");
                }
            }
            // The details are not the ones of the task list.
            let screen = screen(&mut app, 130, 30);
            assert!(screen.contains("NAR-9"), "{screen}");
            assert!(screen.contains("History"), "{screen}");
        }

        fn steps(count: usize) -> Vec<narsor_protocol::api::Position> {
            (1..=count)
                .map(|n| archived_step(&format!("step{n:02}"), "claude", "opus", 0.1))
                .collect()
        }

        /// The step selected on the selected history entry.
        fn selected_step(app: &TaskApp) -> Option<String> {
            app.history()?
                .selected_detail()?
                .progress()
                .selected_label()
                .map(str::to_string)
        }

        #[test]
        fn enter_on_a_step_of_an_archived_run_opens_nothing_and_j_moves_the_cursor() {
            let mut app = opened();
            app.on_history_timeline("old", Ok(archived_timeline("old", steps(2))));
            press(&mut app, KeyCode::Enter);
            assert_eq!(selected_step(&app).as_deref(), Some("step01 #1"));
            for code in [KeyCode::Enter, KeyCode::Right] {
                press(&mut app, code);
            }
            let history = app.history().unwrap();
            let progress = history.selected_detail().unwrap().progress();
            assert!(progress.step_view().is_none(), "no step conversation opens");
            assert_eq!(selected_step(&app).as_deref(), Some("step01 #1"));
            press(&mut app, KeyCode::Down);
            assert_eq!(selected_step(&app).as_deref(), Some("step02 #1"));
        }

        #[test]
        fn the_cursor_stops_at_both_ends_of_an_archived_run() {
            let mut app = opened();
            app.on_history_timeline("old", Ok(archived_timeline("old", steps(30))));
            press(&mut app, KeyCode::Enter);
            press(&mut app, KeyCode::End);
            assert_eq!(selected_step(&app).as_deref(), Some("step30 #1"));
            press(&mut app, KeyCode::Down);
            assert_eq!(selected_step(&app).as_deref(), Some("step30 #1"));
            press(&mut app, KeyCode::Home);
            assert_eq!(selected_step(&app).as_deref(), Some("step01 #1"));
            press(&mut app, KeyCode::Up);
            assert_eq!(selected_step(&app).as_deref(), Some("step01 #1"));
            press(&mut app, KeyCode::Down);
            assert_eq!(selected_step(&app).as_deref(), Some("step02 #1"));
        }

        #[test]
        fn an_entry_keeps_its_step_when_read_again_and_when_the_list_moves_away_and_back() {
            let mut app = opened();
            app.on_history_timeline("old", Ok(archived_timeline("old", steps(5))));
            app.on_history_timeline("older", Ok(archived_timeline("older", steps(5))));
            press(&mut app, KeyCode::Enter);
            for _ in 0..2 {
                press(&mut app, KeyCode::Down);
            }
            assert_eq!(selected_step(&app).as_deref(), Some("step03 #1"));
            // The same entry read again keeps its step.
            app.on_history_timeline("old", Ok(archived_timeline("old", steps(5))));
            assert_eq!(selected_step(&app).as_deref(), Some("step03 #1"));
            // Another entry has its own, and the first keeps its own.
            press(&mut app, KeyCode::Esc);
            press(&mut app, KeyCode::Down);
            assert_eq!(selected_step(&app).as_deref(), Some("step01 #1"));
            press(&mut app, KeyCode::Up);
            assert_eq!(selected_step(&app).as_deref(), Some("step03 #1"));
            // A step that is gone from the read falls back to the first.
            app.on_history_timeline("old", Ok(archived_timeline("old", steps(2))));
            assert_eq!(selected_step(&app).as_deref(), Some("step01 #1"));
        }

        #[test]
        fn a_failed_or_empty_read_of_an_archived_run_leaves_no_cursor() {
            let mut app = opened();
            app.on_history_timeline(
                "old",
                Err(narsor::api::ClientError::Unavailable("refused".into())),
            );
            let mut nothing_kept = archived_timeline("older", Vec::new());
            nothing_kept.timeline = None;
            app.on_history_timeline("older", Ok(nothing_kept));
            press(&mut app, KeyCode::Enter);
            press(&mut app, KeyCode::Down);
            assert_eq!(selected_step(&app), None);
            press(&mut app, KeyCode::Esc);
            press(&mut app, KeyCode::Down);
            assert_eq!(selected_step(&app), None);
        }

        #[test]
        fn the_history_axis_lists_the_step_keys_and_no_follow() {
            let stack = Stack::layered(Context::HistoryAxis, Context::HistoryDetails);
            let keys = keymap::help_entries(stack)
                .iter()
                .flat_map(|entry| entry.keys.split('/').map(str::to_string))
                .collect::<Vec<_>>();
            for key in ["↓", "↑", "Home", "End"] {
                assert!(keys.iter().any(|bound| bound == key), "{key}: {keys:?}");
            }
            assert!(!keys.iter().any(|bound| bound == "f"), "{keys:?}");
        }

        #[tokio::test]
        async fn a_failed_read_of_an_archived_run_is_read_again_when_the_entry_is_selected_anew() {
            let mut app = opened();
            app.sync_detail().await;
            let failed = |app: &TaskApp| {
                app.history()
                    .unwrap()
                    .selected_detail()
                    .and_then(|detail| detail.progress().failure().map(str::to_string))
            };
            assert_eq!(
                failed(&app).as_deref(),
                Some("no connection to the server"),
                "the server is out of reach"
            );
            let revision = app.history().unwrap().selected_entry().unwrap().revision;
            let due = |app: &TaskApp| {
                app.history()
                    .unwrap()
                    .selected_detail()
                    .unwrap()
                    .progress()
                    .needs_read(revision)
            };
            assert!(!due(&app), "a failure is not read again on its own");
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Up);
            assert!(due(&app), "selecting the entry anew reads it again");
        }

        #[test]
        fn esc_in_the_details_goes_to_the_history_list_and_esc_there_opens_the_menu() {
            let mut app = opened();
            press(&mut app, KeyCode::Enter);
            assert_eq!(app.focus(), narsor::tui::task_app::Focus::Details);
            press(&mut app, KeyCode::Esc);
            assert_eq!(app.view_kind(), ViewKind::History);
            assert_eq!(app.key_context().base, Context::History);
            press(&mut app, KeyCode::Esc);
            assert_eq!(app.view_kind(), ViewKind::History);
            assert_eq!(
                app.view_menu().selected(),
                Some(MenuItem::View(MainView::History)),
                "the menu opens on the view shown"
            );
        }

        #[test]
        fn the_history_is_read_only_the_task_keys_do_nothing() {
            let mut app = opened();
            for key in [
                'p', 'x', 't', 's', 'a', 'm', 'o', 'n', 'z', '.', 'R', 'H', 'w',
            ] {
                assert_eq!(ch(&mut app, key), Request::None, "{key}");
            }
            assert_eq!(app.view_kind(), ViewKind::History);
            assert!(app.overlay().is_none());
            assert_eq!(app.list().tasks().len(), 1, "the task list is untouched");
        }

        #[test]
        fn an_empty_history_is_an_empty_list_not_an_error() {
            let mut app = app_with(vec![]);
            alt(&mut app, '2');
            app.open_history(listing(vec![], "c"));
            assert!(titles(&app).is_empty());
            let screen = screen(&mut app, 120, 30);
            assert!(screen.contains("the history is empty"), "{screen}");
        }

        use narsor::tui::keymap::Stack;

        #[test]
        fn brackets_switch_the_tabs_from_the_history_list_and_its_details() {
            let mut app = opened();
            ch(&mut app, ']');
            assert_eq!(app.history().unwrap().tab(), DetailTab::Info);
            press(&mut app, KeyCode::Enter);
            assert_eq!(
                app.key_context(),
                Stack::layered(Context::Reading, Context::HistoryDetails)
            );
            ch(&mut app, ']');
            assert_eq!(app.history().unwrap().tab(), DetailTab::Progress);
            ch(&mut app, '[');
            assert_eq!(app.history().unwrap().tab(), DetailTab::Info);
            ch(&mut app, '[');
            assert_eq!(app.history().unwrap().tab(), DetailTab::Progress);
            assert_eq!(
                app.key_context(),
                Stack::layered(Context::HistoryAxis, Context::HistoryDetails),
                "the timeline of a closed run"
            );
            press(&mut app, KeyCode::Right);
            assert_eq!(app.history().unwrap().tab(), DetailTab::Progress);
            press(&mut app, KeyCode::Esc);
            assert_eq!(app.key_context(), Stack::from(Context::History));
        }

        #[test]
        fn tab_and_shift_tab_switch_history_panels_without_enabling_task_actions() {
            let mut app = opened();
            let selected = app.history().unwrap().selected();
            press(&mut app, KeyCode::Tab);
            assert_eq!(app.focus(), narsor::tui::task_app::Focus::Details);
            assert_eq!(app.key_context().base, Context::HistoryDetails);
            assert_eq!(app.history().unwrap().selected(), selected);
            assert_eq!(
                narsor::tui::keymap::lookup(app.key_context(), &KeyEvent::from(KeyCode::Char('p'))),
                None,
                "history details expose no task mutation actions"
            );
            press(&mut app, KeyCode::BackTab);
            assert_eq!(app.focus(), narsor::tui::task_app::Focus::List);
            assert_eq!(app.key_context().base, Context::History);
            assert_eq!(app.history().unwrap().selected(), selected);
        }

        /// A history of three entries, NAR-9 newest, then NAR-8 and NAR-7.
        fn opened_with_three() -> TaskApp {
            let mut app = app_with(vec![titled(queued("a", 1), "NAR-1")]);
            app.open_history(listing(
                vec![
                    archived("nine", "NAR-9", 9),
                    archived("eight", "NAR-8", 8),
                    archived("seven", "NAR-7", 7),
                ],
                "c",
            ));
            app
        }

        fn selected_title(app: &TaskApp) -> String {
            let entry = app.history().unwrap().selected_entry().unwrap();
            narsor::tui::task_app::list::title_of(entry)
        }

        /// AE2: the history is kept while another view is shown and comes
        /// back at once, as it was left.
        #[tokio::test]
        async fn the_history_comes_back_with_its_selection_and_tab_without_a_read_to_wait_for() {
            let mut app = opened_with_three();
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Down);
            ch(&mut app, ']');
            assert_eq!(selected_title(&app), "NAR-7");

            app.perform(Request::SwitchView(MainView::Tasks)).await;
            assert_eq!(app.view_kind(), ViewKind::Tasks);
            assert_eq!(app.list().selected_id(), Some("a"));

            app.perform(Request::SwitchView(MainView::History)).await;
            assert_eq!(app.view_kind(), ViewKind::History);
            assert_eq!(selected_title(&app), "NAR-7");
            assert_eq!(app.history().unwrap().tab(), DetailTab::Info);
            let screen = screen(&mut app, 120, 30);
            assert!(!screen.contains("wczytuję"), "{screen}");
        }

        #[test]
        fn a_refresh_without_the_selected_entry_selects_the_nearest_one() {
            let mut app = opened_with_three();
            press(&mut app, KeyCode::Down);
            ch(&mut app, ']');
            assert_eq!(selected_title(&app), "NAR-8");

            app.open_history(listing(
                vec![archived("nine", "NAR-9", 9), archived("seven", "NAR-7", 7)],
                "d",
            ));
            assert_eq!(selected_title(&app), "NAR-7", "the entry now at its row");
            assert_eq!(app.history().unwrap().tab(), DetailTab::Info);

            app.open_history(listing(vec![], "e"));
            assert!(app.history().unwrap().selected_entry().is_none());
        }

        /// The regression of the early return: a view opens from another
        /// view, not only from Tasks, and the view left is kept.
        #[tokio::test]
        async fn the_repositories_open_from_the_history_and_the_history_waits() {
            let mut app = opened_with_three();
            press(&mut app, KeyCode::Down);
            app.dispatch(Request::SwitchView(MainView::Repositories))
                .await;
            assert_eq!(app.main_view(), MainView::Repositories);
            app.open_repositories(narsor_registry());
            assert_eq!(app.view_kind(), ViewKind::Repositories);

            app.perform(Request::SwitchView(MainView::History)).await;
            assert_eq!(app.view_kind(), ViewKind::History);
            assert_eq!(selected_title(&app), "NAR-8");
        }

        #[tokio::test]
        async fn esc_while_the_automations_open_from_the_history_gives_the_history_back() {
            let mut app = opened_with_three();
            press(&mut app, KeyCode::Down);
            app.dispatch(Request::SwitchView(MainView::Queues)).await;
            assert!(matches!(app.view_kind(), ViewKind::Opening(_)));

            press(&mut app, KeyCode::Esc);
            assert_eq!(app.view_kind(), ViewKind::History);
            assert_eq!(selected_title(&app), "NAR-8");
            // The read that was given up changes nothing when it ends.
            app.perform(Request::None).await;
            assert_eq!(app.view_kind(), ViewKind::History);
        }

        #[test]
        fn keys_and_help_of_the_history_come_from_the_map() {
            let app = opened();
            assert_eq!(app.key_context().base, Context::History);
            let keys = keymap::hints(Context::History);
            assert!(keys.iter().all(|(_, label)| *label != "resume"));
            assert_eq!(
                keymap::lookup(
                    Context::History,
                    &KeyEvent::new(KeyCode::Char('w'), KeyModifiers::NONE)
                ),
                None
            );
            let entry = app.history().unwrap().selected_entry().unwrap();
            assert_eq!(entry.task_id.as_str(), "old");
        }
    }

    // -- a clone ---------------------------------------------------------------

    mod clone {
        use super::*;
        use narsor::tui::stepped::Stage;
        use narsor::tui::task_app::actions::Overlay;
        use narsor::tui::task_app::new_task::CloneSource;
        use narsor_protocol::controller::CloneDraft;

        /// `.` on the selected task, then *Clone*, confirmed if the panel asks.
        fn choose_clone(app: &mut TaskApp) -> Request {
            ch(app, '.');
            let labels = app
                .overlay()
                .and_then(Overlay::actions)
                .map(|panel| panel.labels())
                .unwrap_or_default();
            let index = labels
                .iter()
                .position(|label| label == "Clone")
                .unwrap_or_else(|| panic!("no Clone in {labels:?}"));
            ch(app, char::from(b'1' + u8::try_from(index).unwrap()));
            let request = app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
            let confirming = app
                .overlay()
                .and_then(Overlay::actions)
                .is_some_and(|panel| panel.form().stage() == Stage::Confirm);
            if request == Request::None && confirming {
                return app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
            }
            request
        }

        /// A draft of `implement-feature` at `version`, cloned from a task
        /// that ran `source_version`.
        fn draft(version: u32, source_version: u32) -> CloneDraft {
            serde_json::from_value(json!({
                "source_task_id": "a",
                "source_workflow_version": source_version,
                "launch": {
                    "workflow_id": "implement-feature",
                    "workflow_version": version,
                    "inputs": { "ticket_id": "NAR-7", "attempts": 3, "dry_run": true },
                    "workspaces": { "target_repo": { "repository": "narsor", "branch": "feat/login" } },
                    "ticket": "NAR-7",
                    "title": "Retry the login"
                },
                "notices": ["input 'old' is no longer declared by the workflow; left out"]
            }))
            .unwrap()
        }

        /// The catalogue of [`workflows`] with `implement-feature` at `version`.
        fn workflows_at(version: u32) -> WorkflowListResponse {
            let mut catalogue = workflows();
            catalogue.workflows[0].version = Some(version);
            catalogue
        }

        fn source() -> CloneSource {
            CloneSource {
                task_id: "a".to_string(),
                title: "NAR-1".to_string(),
            }
        }

        #[test]
        fn clone_opens_the_form_filled_from_the_draft_and_sends_it_as_a_new_task() {
            let mut app = app_with(vec![titled(queued("a", 1), "NAR-1")]);
            assert_eq!(choose_clone(&mut app), Request::OpenClone(source()));
            assert!(app.overlay().is_none(), "the panel closes");

            app.open_clone(&source(), workflows(), narsor_registry(), Ok(draft(1, 1)));

            assert_eq!(app.view_kind(), ViewKind::NewTask);
            let form = app.new_task_form().unwrap();
            assert_eq!(
                form.chooser().selected_item().unwrap().label,
                "implement-feature"
            );
            assert_eq!(
                form.notes(),
                ["input 'old' is no longer declared by the workflow; left out"],
                "the same version gives no version note"
            );
            let label = "implement-feature";
            assert_eq!(field_value(&app, label, TICKET_FIELD), "NAR-7");
            assert_eq!(field_value(&app, label, TITLE_FIELD), "Retry the login");
            assert_eq!(
                field_value(&app, label, "target_repo · repository"),
                "narsor"
            );
            assert_eq!(
                field_value(&app, label, "target_repo · branch"),
                "feat/login"
            );
            assert_eq!(field_value(&app, label, "attempts"), "3");
            assert_eq!(field_value(&app, label, "dry_run"), "true");

            let mut request = Request::None;
            for _ in 0..12 {
                request = press(&mut app, KeyCode::Enter);
                if request != Request::None {
                    break;
                }
            }
            assert!(matches!(request, Request::SendTask(_)), "{request:?}");
            let sent = &app.outgoing()[0].request;
            assert_ne!(sent.task_id.as_deref(), Some("a"), "a new task id");
            let launch = &sent.launch;
            assert_eq!(launch.workflow_id, "implement-feature");
            assert_eq!(
                launch.inputs,
                json!({ "ticket_id": "NAR-7", "attempts": 3, "dry_run": true })
            );
            assert_eq!(
                launch.workspaces["target_repo"],
                WorkspaceRequest {
                    repository: Some("narsor".to_string()),
                    branch: Some("feat/login".to_string()),
                    commit: None,
                }
            );
            assert_eq!(launch.ticket.as_deref(), Some("NAR-7"));
            assert_eq!(launch.title.as_deref(), Some("Retry the login"));
        }

        #[test]
        fn the_form_says_the_new_task_uses_the_current_workflow_version() {
            // Covers AE4.
            let mut app = app_with(vec![titled(queued("a", 1), "NAR-1")]);
            app.open_clone(
                &source(),
                workflows_at(5),
                narsor_registry(),
                Ok(draft(5, 3)),
            );
            let text = screen(&mut app, 200, 50);
            assert!(
                text.contains("The new task uses implement-feature v5; the source task ran v3."),
                "{text}"
            );
        }

        #[test]
        fn a_refused_draft_says_why_and_opens_no_form() {
            // Covers AE5.
            let mut app = app_with(vec![titled(queued("a", 1), "NAR-1")]);
            open_form(&mut app);
            typed(&mut app, "NAR-99");
            press(&mut app, KeyCode::Esc);
            let refusal = ClientError::Refused {
                code: "invalid_request".to_string(),
                message: "workflow 'implement-feature' is not in the catalogue".to_string(),
            };

            let request = app.open_clone(&source(), workflows(), narsor_registry(), Err(refusal));

            assert_eq!(request, Request::None);
            assert_ne!(app.view_kind(), ViewKind::NewTask);
            assert!(
                note(&app).contains("workflow 'implement-feature' is not in the catalogue"),
                "{}",
                note(&app)
            );
            assert!(
                app.remembered_new_task().is_some(),
                "a refusal leaves what was typed for N"
            );
        }
    }

    // -- over the wire ---------------------------------------------------------

    mod over_the_wire {}

    // -- the repositories ------------------------------------------------------

    // -- a paste ----------------------------------------------------------------

    mod paste {
        use super::*;

        /// The form over a workflow with a short field and a required prompt,
        /// the keys in the prompt.
        fn prompt_form(app: &mut TaskApp) {
            ch(app, 'N');
            app.open_new_task(
                catalogue(vec![catalogue_workflow(
                    "write",
                    "Pisze.",
                    vec![
                        workflow_input("ticket_id", ParamType::String, false, None),
                        workflow_input("prompt", ParamType::Text, true, None),
                    ],
                )]),
                narsor_registry(),
            );
            press(app, KeyCode::Enter);
            // The focus starts on the first field; the prompt is below it,
            // under the form's own ticket and title fields.
            for _ in 0..3 {
                press(app, KeyCode::Down);
            }
            assert_eq!(app.key_context().base, Context::Form);
        }

        #[test]
        fn lines_pasted_into_the_prompt_stay_lines_and_send_nothing() {
            let mut app = app_with(vec![]);
            prompt_form(&mut app);
            app.on_paste("pierwsza\ndruga\ntrzecia");
            assert_eq!(
                field_value(&app, "write", "prompt"),
                "pierwsza\ndruga\ntrzecia"
            );
            assert_eq!(app.view_kind(), ViewKind::NewTask);
            assert!(app.outgoing().is_empty(), "a paste sends nothing");
            typed(&mut app, "!");
            assert_eq!(
                field_value(&app, "write", "prompt"),
                "pierwsza\ndruga\ntrzecia!",
                "the cursor is after the pasted text"
            );
        }

        #[test]
        fn pasted_lines_can_be_edited_and_enter_sends_them() {
            let mut app = app_with(vec![]);
            prompt_form(&mut app);
            app.on_paste("a\nb\nc");
            press(&mut app, KeyCode::Up);
            typed(&mut app, "X");
            let Request::SendTask(_) = press(&mut app, KeyCode::Enter) else {
                panic!("Enter after a paste still sends");
            };
            let request = &app.outgoing()[0].request;
            assert_eq!(request.launch.inputs["prompt"], json!("a\nbX\nc"));
        }

        #[test]
        fn a_pasted_prompt_is_a_draft_that_outlives_closing_the_form() {
            let mut app = app_with(vec![]);
            prompt_form(&mut app);
            app.on_paste("długi\nlog");
            assert!(app
                .detail()
                .draft(DRAFT_KEY)
                .is_some_and(|text| text.contains("długi\nlog")));
            press(&mut app, KeyCode::Esc);
            press(&mut app, KeyCode::Esc);
            assert_eq!(app.view_kind(), ViewKind::Tasks);
            prompt_form(&mut app);
            assert_eq!(field_value(&app, "write", "prompt"), "długi\nlog");
        }

        #[test]
        fn a_paste_on_the_list_of_workflows_is_ignored() {
            let mut app = app_with(vec![]);
            open_form(&mut app);
            let before = app.new_task_form().unwrap().chooser().selected();
            app.on_paste("q\nj\n");
            assert_eq!(app.view_kind(), ViewKind::NewTask);
            assert!(!app.should_quit());
            assert_eq!(app.new_task_form().unwrap().chooser().selected(), before);
            assert_eq!(field_value(&app, "implement-feature", "ticket_id"), "");
            assert!(!app.detail().has_drafts());
        }

        #[test]
        fn a_path_pasted_into_the_repository_form_stays_on_one_line() {
            let mut app = with_owner_folder(app_with(vec![]));
            alt(&mut app, '4');
            app.open_repositories(narsor_registry());
            ch(&mut app, 'a');
            press(&mut app, KeyCode::Enter);
            app.on_paste("/srv/git/narsor\n");
            let form = app.repositories().unwrap().form().expect("the form");
            assert_eq!(form.fields_of(0)[0].value(), "/srv/git/narsor ");
            assert!(form.is_typing(), "the keys stay in the field");
            assert!(app.detail().has_drafts(), "the pasted text is a draft");
        }

        #[test]
        fn a_paste_on_the_list_of_repositories_or_in_the_history_is_ignored() {
            let mut app = app_with(vec![]);
            alt(&mut app, '4');
            app.open_repositories(narsor_registry());
            app.on_paste("a\nd\n");
            assert!(app.repositories().unwrap().form().is_none());
            assert_eq!(app.view_kind(), ViewKind::Repositories);

            let mut app = app_with(vec![]);
            alt(&mut app, '2');
            app.open_history(listing(vec![archived("old", "NAR-9", 5)], "c"));
            app.on_paste("q\nq\n");
            assert_eq!(app.view_kind(), ViewKind::History);
            assert!(!app.should_quit());
        }
    }

    /// The repository and branch of each workspace the workflow leaves to be
    /// chosen: the branch preselected, suggested from the server's list,
    /// typed freely, and sent as it stands.
    mod branch_field {
        use std::collections::HashMap;
        use std::sync::{Arc, Mutex};

        use super::*;
        use narsor::api::{BranchRead, BranchSource};
        use narsor::tui::input_form::{branch_field_name, repository_field_name};

        /// The branches the server would list, by repository id; a repository
        /// that is not in the map fails to list.
        #[derive(Default)]
        struct Remotes {
            lists: Mutex<HashMap<String, Result<Vec<String>, String>>>,
            reads: Mutex<Vec<String>>,
        }

        impl Remotes {
            fn listing(entries: &[(&str, &[&str])]) -> Arc<Self> {
                let remotes = Arc::new(Self::default());
                for (id, branches) in entries {
                    remotes.set(id, Ok(branches.iter().map(|b| (*b).to_string()).collect()));
                }
                remotes
            }

            fn set(&self, id: &str, answer: Result<Vec<String>, String>) {
                self.lists.lock().unwrap().insert(id.to_string(), answer);
            }

            fn reads(&self) -> Vec<String> {
                self.reads.lock().unwrap().clone()
            }
        }

        impl BranchSource for Remotes {
            fn read_branches(&self, id: &str) -> BranchRead {
                self.reads.lock().unwrap().push(id.to_string());
                let answer = self.lists.lock().unwrap().get(id).cloned();
                Box::pin(async move {
                    match answer {
                        Some(Ok(branches)) => Ok(branches),
                        Some(Err(reason)) => Err(ClientError::Degraded {
                            code: "branches_unavailable".to_string(),
                            message: reason,
                            retry_after: None,
                        }),
                        None => Err(ClientError::NotFound),
                    }
                })
            }
        }

        fn branch_of(workspace: &str) -> String {
            branch_field_name(workspace)
        }

        fn repository_of(workspace: &str) -> String {
            repository_field_name(workspace)
        }

        fn repository_with(
            id: &str,
            default_branch: Option<&str>,
        ) -> narsor_protocol::controller::RepositoryView {
            let mut view = repository(id, &format!("https://example.com/{id}.git"));
            view.default_branch = default_branch.map(str::to_string);
            view
        }

        fn app_reading(remotes: &Arc<Remotes>) -> TaskApp {
            app_with(vec![]).with_branch_source(Arc::clone(remotes) as Arc<dyn BranchSource>)
        }

        /// The form opened over `workflows` and `repositories`, with the reads
        /// the opening asks for done.
        async fn opened(
            app: &mut TaskApp,
            workflows: WorkflowListResponse,
            repositories: Vec<narsor_protocol::controller::RepositoryView>,
        ) {
            ch(app, 'N');
            let request = app.open_new_task(workflows, registry(repositories));
            app.perform(request).await;
        }

        async fn open_default(
            app: &mut TaskApp,
            repositories: Vec<narsor_protocol::controller::RepositoryView>,
        ) {
            opened(app, workflows(), repositories).await;
        }

        fn two_workspaces() -> WorkflowListResponse {
            catalogue(vec![with_workspaces(
                catalogue_workflow(
                    "compare",
                    "Porównuje dwa repozytoria.",
                    vec![workflow_input("ticket_id", ParamType::String, true, None)],
                ),
                vec![workspace("code", None), workspace("docs_repo", None)],
            )])
        }

        /// A key, and the reads it asks for.
        async fn key(app: &mut TaskApp, code: KeyCode) {
            let request = press(app, code);
            app.perform(request).await;
        }

        /// `Enter` into the fields, then `Down` to the field `name` of
        /// `label`.
        fn go_to(app: &mut TaskApp, label: &str, name: &str) {
            press(app, KeyCode::Enter);
            let chooser = app.new_task_form().unwrap().chooser();
            let index = chooser.selected();
            assert_eq!(chooser.selected_item().unwrap().label, label);
            let target = chooser
                .fields_of(index)
                .iter()
                .position(|field| field.name == name)
                .unwrap_or_else(|| panic!("{name} is not a field of {label}"));
            for _ in 0..target {
                press(app, KeyCode::Down);
            }
        }

        fn erase(app: &mut TaskApp, characters: usize) {
            for _ in 0..characters {
                press(app, KeyCode::Backspace);
            }
        }

        fn suggestions(app: &TaskApp, label: &str, name: &str) -> Vec<String> {
            let chooser = app.new_task_form().unwrap().chooser();
            let index = chooser
                .items()
                .iter()
                .position(|item| item.label == label)
                .unwrap();
            chooser
                .fields_of(index)
                .iter()
                .find(|field| field.name == name)
                .unwrap()
                .matching_suggestions()
                .into_iter()
                .map(str::to_string)
                .collect()
        }

        /// The branches the form sends for the workflow it is on, with the
        /// ticket filled in, by workspace.
        fn sent_branches(app: &mut TaskApp) -> std::collections::BTreeMap<String, String> {
            let Request::SendTask(_) = enter_until_send(app) else {
                panic!("a send was expected");
            };
            let request = &app.outgoing()[0].request;
            request
                .launch
                .workspaces
                .iter()
                .filter_map(|(name, choice)| Some((name.clone(), choice.branch.clone()?)))
                .collect()
        }

        /// Types the ticket into the field under the one the keys are in,
        /// which is the `ticket_id` after the last branch field.
        fn fill_ticket_below(app: &mut TaskApp) {
            press(app, KeyCode::Down);
            typed(app, "NAR-18");
        }

        #[tokio::test]
        async fn a_workspace_has_a_branch_field_right_after_its_repository_that_starts_on_the_default(
        ) {
            let remotes = Remotes::listing(&[("docs", &["develop", "main"])]);
            let mut app = app_reading(&remotes);
            open_default(
                &mut app,
                vec![
                    repository_with("docs", Some("develop")),
                    repository_with("narsor", Some("main")),
                ],
            )
            .await;
            let names: Vec<String> = chooser_item(&app, "implement-feature")
                .fields
                .iter()
                .map(|field| field.name.clone())
                .collect();
            assert_eq!(
                names,
                [
                    "Ticket".to_string(),
                    "Title".to_string(),
                    repository_of("target_repo"),
                    branch_of("target_repo"),
                    "ticket_id".to_string(),
                    "attempts".to_string(),
                    "dry_run".to_string(),
                ]
            );
            assert_eq!(
                field_value(&app, "implement-feature", &branch_of("target_repo")),
                "develop"
            );
            assert_eq!(
                chooser_item(&app, "fix-bug").fields.len(),
                3,
                "a workflow without a workspace to choose has no branch field"
            );
        }

        #[tokio::test]
        async fn the_list_of_the_server_is_offered_and_narrows_to_what_is_typed() {
            let remotes = Remotes::listing(&[("docs", &["main", "develop", "feature/x"])]);
            let mut app = app_reading(&remotes);
            open_default(&mut app, vec![repository_with("docs", Some("main"))]).await;
            let name = branch_of("target_repo");
            go_to(&mut app, "implement-feature", &name);
            assert_eq!(remotes.reads(), ["docs"]);
            assert_eq!(
                suggestions(&app, "implement-feature", &name),
                ["main", "develop", "feature/x"],
                "the untouched default does not narrow the list"
            );
            erase(&mut app, 4);
            typed(&mut app, "dev");
            assert_eq!(suggestions(&app, "implement-feature", &name), ["develop"]);
            erase(&mut app, 3);
            typed(&mut app, "X");
            assert_eq!(suggestions(&app, "implement-feature", &name), ["feature/x"]);
        }

        #[tokio::test]
        async fn a_suggestion_taken_with_the_right_arrow_is_what_is_sent() {
            let remotes = Remotes::listing(&[("docs", &["main", "develop", "feature/x"])]);
            let mut app = app_reading(&remotes);
            open_default(&mut app, vec![repository_with("docs", Some("main"))]).await;
            let name = branch_of("target_repo");
            go_to(&mut app, "implement-feature", &name);
            erase(&mut app, 4);
            typed(&mut app, "dev");
            press(&mut app, KeyCode::Right);
            assert_eq!(field_value(&app, "implement-feature", &name), "develop");
            fill_ticket_below(&mut app);
            assert_eq!(
                sent_branches(&mut app),
                [("target_repo".to_string(), "develop".to_string())].into()
            );
        }

        #[tokio::test]
        async fn the_right_arrow_steps_through_the_suggestions_of_what_was_typed() {
            let remotes = Remotes::listing(&[("docs", &["main", "release/1", "release/2"])]);
            let mut app = app_reading(&remotes);
            open_default(&mut app, vec![repository_with("docs", Some("main"))]).await;
            let name = branch_of("target_repo");
            go_to(&mut app, "implement-feature", &name);
            erase(&mut app, 4);
            typed(&mut app, "rel");
            for expected in ["release/1", "release/2", "release/1"] {
                press(&mut app, KeyCode::Right);
                assert_eq!(field_value(&app, "implement-feature", &name), expected);
            }
        }

        #[tokio::test]
        async fn a_branch_the_list_does_not_have_is_accepted_and_sent() {
            let remotes = Remotes::listing(&[("docs", &["main", "develop"])]);
            let mut app = app_reading(&remotes);
            open_default(&mut app, vec![repository_with("docs", Some("main"))]).await;
            let name = branch_of("target_repo");
            go_to(&mut app, "implement-feature", &name);
            erase(&mut app, 4);
            typed(&mut app, "feature/nowy");
            assert!(suggestions(&app, "implement-feature", &name).is_empty());
            fill_ticket_below(&mut app);
            assert_eq!(
                sent_branches(&mut app),
                [("target_repo".to_string(), "feature/nowy".to_string())].into()
            );
            assert!(app.outgoing()[0].task_id.starts_with("task-"));
        }

        #[tokio::test]
        async fn a_list_that_cannot_be_read_says_why_and_leaves_a_plain_text_field() {
            let remotes = Remotes::default();
            remotes.set("docs", Err("brak dostępu do remote".to_string()));
            let remotes = Arc::new(remotes);
            let mut app = app_reading(&remotes);
            open_default(&mut app, vec![repository_with("docs", Some("main"))]).await;
            let warning = app.notifier().latest().expect("a warning").clone();
            assert_eq!(warning.severity, Severity::Warning);
            assert!(
                warning.text.contains("brak dostępu do remote"),
                "{}",
                warning.text
            );
            assert!(warning.text.contains("docs"), "{}", warning.text);
            let name = branch_of("target_repo");
            go_to(&mut app, "implement-feature", &name);
            assert!(suggestions(&app, "implement-feature", &name).is_empty());
            erase(&mut app, 4);
            typed(&mut app, "feature/x");
            fill_ticket_below(&mut app);
            assert_eq!(
                sent_branches(&mut app),
                [("target_repo".to_string(), "feature/x".to_string())].into()
            );
        }

        #[tokio::test]
        async fn changing_the_repository_puts_its_default_in_the_field_and_reads_its_list() {
            let remotes = Remotes::listing(&[
                ("docs", &["develop", "main"]),
                ("narsor", &["main", "trunk"]),
            ]);
            let mut app = app_reading(&remotes);
            open_default(
                &mut app,
                vec![
                    repository_with("docs", Some("develop")),
                    repository_with("narsor", Some("trunk")),
                ],
            )
            .await;
            let name = branch_of("target_repo");
            go_to(&mut app, "implement-feature", &name);
            erase(&mut app, 7);
            typed(&mut app, "wlasny");
            press(&mut app, KeyCode::Up);
            key(&mut app, KeyCode::Right).await;
            assert_eq!(
                field_value(&app, "implement-feature", &repository_of("target_repo")),
                "narsor"
            );
            assert_eq!(field_value(&app, "implement-feature", &name), "trunk");
            assert_eq!(
                suggestions(&app, "implement-feature", &name),
                ["main", "trunk"]
            );
            assert_eq!(remotes.reads(), ["docs", "narsor"]);
        }

        #[tokio::test]
        async fn two_workspaces_have_two_independent_branch_fields() {
            let remotes = Remotes::listing(&[("docs", &["main", "a"]), ("narsor", &["main", "b"])]);
            let mut app = app_reading(&remotes);
            opened(
                &mut app,
                two_workspaces(),
                vec![
                    repository_with("docs", Some("main")),
                    repository_with("narsor", Some("main")),
                ],
            )
            .await;
            let names: Vec<String> = chooser_item(&app, "compare")
                .fields
                .iter()
                .map(|field| field.name.clone())
                .collect();
            assert_eq!(
                names,
                [
                    "Ticket".to_string(),
                    "Title".to_string(),
                    repository_of("code"),
                    branch_of("code"),
                    repository_of("docs_repo"),
                    branch_of("docs_repo"),
                    "ticket_id".to_string(),
                ]
            );
            // The second repository is another one.
            go_to(&mut app, "compare", &repository_of("docs_repo"));
            key(&mut app, KeyCode::Right).await;
            press(&mut app, KeyCode::Down);
            erase(&mut app, 4);
            typed(&mut app, "b");
            assert_eq!(field_value(&app, "compare", &branch_of("code")), "main");
            fill_ticket_below(&mut app);
            assert_eq!(
                sent_branches(&mut app),
                [
                    ("code".to_string(), "main".to_string()),
                    ("docs_repo".to_string(), "b".to_string())
                ]
                .into(),
                "each workspace sends the branch it shows"
            );
        }

        #[tokio::test]
        async fn a_repository_without_a_default_starts_empty_and_sends_no_branch_untouched() {
            let remotes = Remotes::listing(&[("docs", &["master"])]);
            let mut app = app_reading(&remotes);
            open_default(&mut app, vec![repository_with("docs", None)]).await;
            assert_eq!(field_value_or_empty(&app, &branch_of("target_repo")), "");
            fill_ticket(&mut app, "NAR-18");
            assert!(sent_branches(&mut app).is_empty());
        }

        fn field_value_or_empty(app: &TaskApp, name: &str) -> String {
            let chooser = app.new_task_form().unwrap().chooser();
            let index = chooser
                .items()
                .iter()
                .position(|item| item.label == "implement-feature")
                .unwrap();
            chooser
                .fields_of(index)
                .iter()
                .find(|field| field.name == name)
                .unwrap()
                .value()
                .to_string()
        }

        #[tokio::test]
        async fn an_untouched_form_sends_the_branch_it_shows_and_asks_nothing_when_left() {
            let remotes = Remotes::listing(&[("docs", &["main"])]);
            let mut app = app_reading(&remotes);
            open_default(&mut app, vec![repository_with("docs", Some("main"))]).await;
            assert_eq!(app.new_task_form().unwrap().draft_text(), "");
            fill_ticket(&mut app, "NAR-18");
            let Request::SendTask(_) = enter_until_send(&mut app) else {
                panic!("a send was expected");
            };
            let request = &app.outgoing()[0].request;
            assert_eq!(
                request.launch.workspaces,
                [(
                    "target_repo".to_string(),
                    WorkspaceRequest {
                        repository: Some("docs".to_string()),
                        branch: Some("main".to_string()),
                        commit: None,
                    }
                )]
                .into()
            );
        }

        #[tokio::test]
        async fn the_base_branch_of_the_workspace_is_suggested_whatever_the_repository() {
            let remotes = Remotes::listing(&[("docs", &["main"]), ("narsor", &["trunk"])]);
            let mut app = app_reading(&remotes);
            opened(
                &mut app,
                catalogue(vec![with_workspaces(
                    catalogue_workflow("flow", "Opis.", vec![]),
                    vec![workspace("code", Some("jojo"))],
                )]),
                vec![
                    repository_with("docs", Some("main")),
                    repository_with("narsor", Some("trunk")),
                ],
            )
            .await;
            assert_eq!(field_value(&app, "flow", &branch_of("code")), "jojo");
            go_to(&mut app, "flow", &repository_of("code"));
            key(&mut app, KeyCode::Right).await;
            assert_eq!(field_value(&app, "flow", &repository_of("code")), "narsor");
            assert_eq!(field_value(&app, "flow", &branch_of("code")), "jojo");
        }

        #[tokio::test]
        async fn a_pasted_branch_goes_into_the_field_and_narrows_the_list() {
            let remotes = Remotes::listing(&[("docs", &["main", "feature/x", "feature/y"])]);
            let mut app = app_reading(&remotes);
            open_default(&mut app, vec![repository_with("docs", Some("main"))]).await;
            let name = branch_of("target_repo");
            go_to(&mut app, "implement-feature", &name);
            erase(&mut app, 4);
            app.on_paste("feature/\n");
            assert_eq!(field_value(&app, "implement-feature", &name), "feature/ ");
            assert_eq!(
                suggestions(&app, "implement-feature", &name),
                ["feature/x", "feature/y"]
            );
        }
    }

    mod repositories {
        use super::*;

        fn names(app: &TaskApp) -> Vec<String> {
            app.repositories()
                .unwrap()
                .repositories()
                .iter()
                .map(|repository| repository.id.clone())
                .collect()
        }

        #[test]
        fn the_list_shows_what_is_registered_with_a_description_and_a_remote_only_form_for_a_remote_server(
        ) {
            let mut app = with_owner_folder(app_with(vec![]));
            app.set_capabilities(capabilities(false));
            assert_eq!(
                alt(&mut app, '4'),
                Request::SwitchView(MainView::Repositories)
            );
            app.open_repositories(narsor_registry());
            assert_eq!(app.view_kind(), ViewKind::Repositories);
            assert_eq!(names(&app), ["docs", "narsor"]);
            assert_eq!(app.key_context().base, Context::Repositories);
            let screen = screen(&mut app, 130, 30);
            for expected in [
                "Repositories (2)",
                "docs",
                "narsor",
                "git@github.com:acme/docs.git",
            ] {
                assert!(screen.contains(expected), "{expected}:\n{screen}");
            }

            ch(&mut app, 'a');
            let form = app.repositories().unwrap().form().expect("the form");
            let remote = &form.items()[0].fields[1];
            assert_eq!(remote.name, "remote");
            assert!(
                remote
                    .description
                    .as_deref()
                    .is_some_and(|text| text.contains("a remote git URL only")),
                "{:?}",
                remote.description
            );
        }

        #[test]
        fn d_asks_y_n_and_n_removes_nothing() {
            let mut app = with_owner_folder(app_with(vec![]));
            alt(&mut app, '4');
            app.open_repositories(narsor_registry());
            press(&mut app, KeyCode::Down);
            ch(&mut app, 'd');
            let window = app
                .overlay()
                .and_then(|overlay| overlay.confirmation())
                .expect("the window");
            assert!(window.heading().contains("Delete the repository"));
            assert!(window.lines().iter().any(|line| line.contains("narsor")));
            assert_eq!(app.key_context().base, Context::Confirm);
            assert_eq!(ch(&mut app, 'n'), Request::None);
            assert!(app.overlay().is_none());
            // The window survives a re-read of the task list.
            ch(&mut app, 'd');
            app.load(listing(vec![], "d"));
            assert!(
                app.overlay().is_some(),
                "it is not about a task of the list"
            );
            assert_eq!(
                ch(&mut app, 'y'),
                Request::RemoveRepository("narsor".to_string())
            );
        }

        #[test]
        fn removing_needs_no_connection_because_it_changes_the_folder() {
            let mut app = with_owner_folder(app_with(vec![]));
            alt(&mut app, '4');
            app.open_repositories(narsor_registry());
            ch(&mut app, 'd');
            app.on_stream(Some(Err(ClientError::Unavailable("gone".to_string()))));
            assert_eq!(
                ch(&mut app, 'y'),
                Request::RemoveRepository("docs".to_string())
            );
        }

        #[test]
        fn esc_leaves_the_form_and_then_opens_the_view_menu() {
            let mut app = with_owner_folder(app_with(vec![titled(queued("a", 1), "NAR-1")]));
            alt(&mut app, '4');
            app.open_repositories(narsor_registry());
            ch(&mut app, 'a');
            press(&mut app, KeyCode::Enter);
            typed(&mut app, "docs-2");
            assert_eq!(app.key_context().base, Context::Form);
            assert!(app.detail().has_drafts());
            press(&mut app, KeyCode::Esc);
            assert!(app.repositories().unwrap().form().is_none());
            assert!(!app.detail().has_drafts(), "the form was closed");
            press(&mut app, KeyCode::Esc);
            assert_eq!(app.view_kind(), ViewKind::Repositories);
            assert_eq!(
                app.view_menu().selected(),
                Some(MenuItem::View(MainView::Repositories))
            );
        }
    }
}

/// U5: the installation's default harness — the header names it, `h` changes
/// it from the list, the details, the history and the repositories, never
/// from a field being typed into or over another window (R12–R15, AE3, AE4).
mod task_app_harness {

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use serde_json::json;

    use narsor::api::ApiClient;
    use narsor::tui::keymap::Context;

    use narsor::tui::task_app::{DetailTab, Focus, Request, TaskApp};
    use narsor_engine::domain::ExecutionStatus;

    use super::task_app_support::{
        capabilities, catalogue, catalogue_workflow, harness_selection, listing, registry, task,
        titled, with_controller, with_pending, with_runner, HARNESSES,
    };

    fn offline_client() -> ApiClient {
        ApiClient::new("127.0.0.1:9".parse().unwrap(), "token")
    }

    /// A live application over one running task `a`, knowing that the
    /// daemon's harness is `claude-code` from the configuration, or
    /// `override_harness` over it.
    fn app(override_harness: Option<&str>) -> TaskApp {
        let mut app = TaskApp::new(offline_client(), "local", None);
        app.load(listing(vec![titled(running("a"), "NAR-12")], "c"));
        app.set_harness_selection(harness_selection(
            "claude-code",
            override_harness,
            &HARNESSES,
        ));
        app
    }

    fn running(id: &str) -> narsor_engine::controller_protocol::TaskSummary {
        with_runner(
            with_controller(task(id, "running", 1)),
            ExecutionStatus::Running,
            "review",
        )
    }

    /// One key. An `Enter` that asks for the confirmation of a send is
    /// answered with the `Enter` of the window, so a test that says "Enter
    /// sends" still reads so; the window itself is tested with `on_key`.
    fn press(app: &mut TaskApp, code: KeyCode) -> Request {
        let request = app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
        if code == KeyCode::Enter && request == Request::None && app.form_confirming() {
            return app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        }
        request
    }

    fn ch(app: &mut TaskApp, character: char) -> Request {
        press(app, KeyCode::Char(character))
    }

    /// R14: `C` and `h` no longer open the chooser, on the list or on any
    /// tab of the details; the view menu does.
    #[test]
    fn c_and_h_open_nothing_from_the_list_or_any_tab_of_the_details() {
        let mut app = app(None);
        assert_eq!(app.focus(), Focus::List);
        for key in ['C', 'h'] {
            assert_eq!(ch(&mut app, key), Request::None, "{key}");
        }
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.focus(), Focus::Details);
        for tab in DetailTab::ALL {
            app.detail_mut().set_tab(tab);
            for key in ['C', 'h'] {
                assert_eq!(ch(&mut app, key), Request::None, "{key} on {tab:?}");
            }
        }
        assert!(app.overlay().is_none());
    }

    /// KTD4: Harness in the view menu opens the chooser from any view, here
    /// over History, which stays shown under it.
    #[tokio::test]
    async fn harness_in_the_view_menu_opens_the_chooser_over_the_history() {
        use narsor::tui::task_app::actions::Overlay;
        use narsor::tui::task_app::view_menu::MenuItem;
        use narsor::tui::task_app::MainView;

        let mut app = app(None);
        app.open_history(listing(vec![], "c"));
        assert_eq!(app.main_view(), MainView::History);
        press(&mut app, KeyCode::Esc);
        for _ in 0..4 {
            press(&mut app, KeyCode::Down);
        }
        assert_eq!(app.view_menu().selected(), Some(MenuItem::Harness));
        let request = press(&mut app, KeyCode::Enter);
        assert_eq!(request, Request::OpenHarness);
        assert!(!app.view_menu().is_open());

        app.perform(request).await;
        assert!(matches!(app.overlay(), Some(Overlay::Harness(_))));
        assert_eq!(app.main_view(), MainView::History);
    }

    #[test]
    fn ae4_h_types_a_letter_in_the_conductors_chat() {
        let mut app = app(None);
        press(&mut app, KeyCode::Enter);
        app.detail_mut().set_tab(DetailTab::Conductor);
        let revision = app.list().selected().unwrap().revision;
        app.on_detail_read(
            "a",
            revision,
            narsor::tui::task_app::detail::DetailRead::Conductor(Ok(
                narsor_protocol::controller::ConductorReadResponse::Available {
                    conductor: Box::new(super::task_app_support::conductor_view(vec![], json!({}))),
                    source: narsor_protocol::controller::ExecutionEventsSource::Runner,
                },
            )),
        );
        press(&mut app, KeyCode::Tab);
        assert_eq!(app.key_context().base, Context::Form);
        assert_eq!(ch(&mut app, 'C'), Request::None);
        assert!(app.overlay().is_none());
        assert_eq!(app.detail().draft("a"), Some("C"));
    }

    #[test]
    fn ae4_h_types_a_letter_in_the_answer_panel() {
        let mut app = TaskApp::new(offline_client(), "local", None);
        let waiting = with_pending(
            running("a"),
            json!({
                "execution_id": "exec-1",
                "state_id": "review",
                "action_execution_id": "act-7",
                "instruction": "Która wersja API?",
                "fields": [{ "name": "answer", "type": "text", "required": true }],
                "continuation": "resume_agent",
                "prefilled_answer": null,
                "episode": "ep-q",
                "requested_at": "2026-10-09T11:54:00Z"
            }),
        );
        app.load(listing(vec![titled(waiting, "NAR-12")], "c"));
        app.set_harness_selection(harness_selection("claude-code", None, &HARNESSES));
        ch(&mut app, ' ');
        press(&mut app, KeyCode::Enter);
        assert!(app.panel_focused());
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.key_context().base, Context::Form);
        assert_eq!(ch(&mut app, 'C'), Request::None);
        assert!(app.overlay().is_none());
        assert!(
            app.detail()
                .draft("a")
                .is_some_and(|draft| draft.contains('C')),
            "{:?}",
            app.detail().draft("a")
        );
    }

    #[test]
    fn ae4_h_types_a_letter_in_the_new_task_form() {
        let mut app = app(None);
        app.set_capabilities(capabilities(true));
        assert_eq!(ch(&mut app, 'N'), Request::OpenNewTask);
        app.open_new_task(
            catalogue(vec![catalogue_workflow(
                "fix-bug",
                "Poprawka błędu.",
                vec![super::task_app_support::workflow_input(
                    "ticket_id",
                    narsor_engine::domain::ParamType::String,
                    true,
                    None,
                )],
            )]),
            registry(vec![]),
        );
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.key_context().base, Context::Form);
        assert_eq!(ch(&mut app, 'C'), Request::None);
        assert!(app.overlay().is_none());
        assert!(app.detail().has_drafts(), "the letter went into the field");
    }
}

/// Automatic resume (R7, R8, R10): what the stream's resume events say on
/// the bar, what an interrupted task is said to wait for, and the
/// conversation read from the task's record going back to live.
mod task_app_auto_resume {
    use chrono::Utc;

    use narsor::api::ApiClient;
    use narsor::cli::task_text::RecordAge;
    use narsor::tui::task_app::detail::DetailRead;
    use narsor::tui::task_app::list::{attention_of, Attention};
    use narsor::tui::task_app::notify::Severity;
    use narsor::tui::task_app::tabs::conversation::{record_badge, AttemptRead, Attempts};
    use narsor::tui::task_app::TaskApp;
    use narsor::tui::transcript::{TranscriptEntry, TranscriptEntryId};
    use narsor_engine::controller_protocol::{ExecutionEventsSource, TaskSummary};
    use narsor_engine::engine::{ConversationState, PositionStatus};
    use narsor_engine::orchestration::{RunnerState, TaskEventKind};

    use super::task_app_support::{
        auto_resumed, event, exhausted, interrupted, listing, position, timeline, titled,
    };

    fn app() -> TaskApp {
        TaskApp::new(
            ApiClient::new("127.0.0.1:9".parse().unwrap(), "token"),
            "local",
            None,
        )
    }

    /// `count` interrupted tasks `t1`…, `NAR-1`…, each resumed automatically
    /// soon.
    fn lost_tasks(count: u32) -> Vec<TaskSummary> {
        (1..=count)
            .map(|n| {
                let mut task = titled(
                    interrupted(&format!("t{n}"), RunnerState::Running, 1, true),
                    &format!("NAR-{n}"),
                );
                task.rank = n;
                task
            })
            .collect()
    }

    fn order(app: &TaskApp) -> Vec<String> {
        app.list()
            .tasks()
            .iter()
            .map(|task| task.task_id.to_string())
            .collect()
    }

    fn note(app: &TaskApp) -> (Severity, String) {
        let note = app.notifier().latest().expect("a notification");
        (note.severity, note.text.clone())
    }

    /// AE1: a resume says so with the task's name; the row keeps its place
    /// and the selection stays.
    #[test]
    fn an_automatic_resume_is_a_notification_and_the_row_stays_put() {
        let mut app = app();
        app.load(listing(lost_tasks(3), "c"));
        let selected = app.list().selected_id().map(str::to_string);
        app.on_stream(auto_resumed("e1", "t2", 2, 1));
        assert_eq!(
            note(&app),
            (
                Severity::Warning,
                "NAR-2: resumed automatically after the runner was lost (attempt 1/5)".to_string()
            )
        );
        assert_eq!(order(&app), ["t1", "t2", "t3"]);
        assert_eq!(app.list().selected_id().map(str::to_string), selected);
        let row = &app.list().tasks()[1];
        assert_eq!(row.runner_state, RunnerState::Provisioning);
        assert_eq!(attention_of(row), Attention::None);
    }

    /// A resume after a controller restart the policy did not count names
    /// no attempt.
    #[test]
    fn an_uncounted_automatic_resume_names_the_restart_not_an_attempt() {
        let mut app = app();
        app.load(listing(lost_tasks(3), "c"));
        app.on_stream(auto_resumed("e1", "t2", 2, 0));
        assert_eq!(
            note(&app),
            (
                Severity::Warning,
                "NAR-2: resumed automatically after the controller restart (beyond the limit of 5 attempts)"
                    .to_string()
            )
        );
    }

    /// Resumes in a row — a restart — are counted in one notification.
    #[test]
    fn resumes_in_a_row_are_counted_in_one_notification() {
        let mut app = app();
        app.load(listing(lost_tasks(5), "c"));
        for (n, task) in ["t1", "t2", "t3"].iter().enumerate() {
            app.on_stream(auto_resumed(&format!("e{n}"), task, 2, 1));
        }
        assert_eq!(
            note(&app),
            (
                Severity::Warning,
                "resumed automatically 3 tasks".to_string()
            )
        );
        app.on_stream(auto_resumed("e4", "t4", 2, 1));
        app.on_stream(auto_resumed("e5", "t5", 2, 1));
        assert_eq!(note(&app).1, "resumed automatically 5 tasks");
        assert_eq!(order(&app), ["t1", "t2", "t3", "t4", "t5"]);
    }

    /// Events the list already shows — replayed when the stream connects
    /// again — say nothing.
    #[test]
    fn replayed_resume_events_raise_no_notification() {
        let mut app = app();
        let mut tasks = lost_tasks(1);
        tasks[0].revision = 5;
        app.load(listing(tasks, "c"));
        app.on_stream(auto_resumed("e1", "t1", 4, 1));
        app.on_stream(auto_resumed("e2", "t1", 5, 1));
        app.on_stream(event(
            "e3",
            "t1",
            5,
            RunnerState::Interrupted,
            TaskEventKind::AutoResumeExhausted {
                attempts: 5,
                reason: "could not resume automatically: pod evicted".to_string(),
            },
        ));
        assert!(app.notifier().latest().is_none());
    }

    /// AE3: giving up is an error with the reason, and the row is marked
    /// for its owner in its place.
    #[test]
    fn giving_up_is_an_error_and_marks_the_row() {
        let mut app = app();
        app.load(listing(lost_tasks(3), "c"));
        app.on_stream(event(
            "e1",
            "t2",
            2,
            RunnerState::Interrupted,
            TaskEventKind::AutoResumeExhausted {
                attempts: 5,
                reason: "could not resume automatically: pod evicted".to_string(),
            },
        ));
        assert_eq!(
            note(&app),
            (
                Severity::Error,
                "NAR-2: automatic resume failed: pod evicted".to_string()
            )
        );
        assert_eq!(attention_of(&app.list().tasks()[1]), Attention::Problem);
        assert_eq!(order(&app), ["t1", "t2", "t3"]);

        app.on_stream(event(
            "e2",
            "t3",
            2,
            RunnerState::Interrupted,
            TaskEventKind::AutoResumeExhausted {
                attempts: 5,
                reason: "could not resume automatically: the workload was lost".to_string(),
            },
        ));
        assert_eq!(note(&app).1, "NAR-3: automatic resume failed: runner lost");
    }

    /// Only the two cases that wait for the owner mark the row.
    #[test]
    fn the_row_is_marked_only_when_the_owner_has_to_act() {
        let planned = interrupted("a", RunnerState::Running, 2, true);
        assert_eq!(attention_of(&planned), Attention::None);
        let pausing = interrupted("a", RunnerState::PauseRequested, 0, false);
        assert_eq!(attention_of(&pausing), Attention::Problem);
        let given_up = exhausted(
            interrupted("a", RunnerState::Running, 6, false),
            "could not resume automatically: pod evicted",
        );
        assert_eq!(attention_of(&given_up), Attention::Problem);
    }

    /// A task that resumes on its own is offered a start anew, not a stop or
    /// a pause: the server says why at the send.
    #[test]
    fn a_task_resuming_on_its_own_is_offered_a_start_anew() {
        use narsor_protocol::controller::TaskActionSurface;
        let labels = |task: &TaskSummary| -> Vec<String> {
            task.actions
                .iter()
                .flatten()
                .filter(|offer| offer.surface == TaskActionSurface::Panel)
                .filter_map(|offer| offer.label.clone())
                .collect()
        };
        let planned = interrupted("a", RunnerState::Running, 2, true);
        assert!(!labels(&planned).contains(&"Stop".to_string()));
        assert!(labels(&planned).contains(&"Start again".to_string()));
        let pausing = interrupted("a", RunnerState::PauseRequested, 0, false);
        assert!(!labels(&pausing).contains(&"Pause".to_string()));
    }

    #[test]
    fn a_record_is_as_old_as_its_largest_whole_unit() {
        assert_eq!(RecordAge::of_seconds(-3), RecordAge::JustNow);
        assert_eq!(RecordAge::of_seconds(59), RecordAge::JustNow);
        assert_eq!(RecordAge::of_seconds(60), RecordAge::Minutes(1));
        assert_eq!(RecordAge::of_seconds(3599), RecordAge::Minutes(59));
        assert_eq!(RecordAge::of_seconds(3600), RecordAge::Hours(1));
        assert_eq!(RecordAge::of_seconds(2 * 86_400 + 5), RecordAge::Days(2));

        let now = Utc::now();
        let ago = |seconds| Some(now - chrono::Duration::seconds(seconds));
        assert_eq!(record_badge(ago(20), now, 80), "record from a moment ago");
        assert_eq!(record_badge(ago(20), now, 12), "record · a moment ago");
        assert_eq!(record_badge(ago(185), now, 80), "record from 3 min ago");
        assert_eq!(record_badge(ago(185), now, 12), "record · 3 min");
        assert_eq!(record_badge(ago(7300), now, 80), "record from 2 h ago");
        assert_eq!(record_badge(ago(90_000), now, 80), "record from 1 d ago");
        assert_eq!(record_badge(None, now, 80), "conversation from the record");
    }

    fn entry(id: &str) -> TranscriptEntry {
        TranscriptEntry::new(
            TranscriptEntryId::from(id),
            vec![format!("line {id}")],
            id.as_bytes().to_vec(),
        )
    }

    fn read(ids: &[&str], next_entry: u64, source: ExecutionEventsSource) -> AttemptRead {
        AttemptRead {
            entries: ids.iter().map(|id| entry(id)).collect(),
            next_entry,
            closed: false,
            truncated_tail: false,
            complete: true,
            no_record: false,
            source,
            recorded_at: (source == ExecutionEventsSource::Storage).then(Utc::now),
        }
    }

    /// R10: an interrupted task's conversation is read from the record; once
    /// the task runs again it is due for a read from where the record
    /// stopped, which comes from the runner and takes the badge away.
    #[test]
    fn back_to_running_the_conversation_is_read_live_from_where_it_stopped() {
        let mut app = app();
        app.load(listing(
            vec![titled(
                interrupted("a", RunnerState::Running, 1, true),
                "NAR-1",
            )],
            "c",
        ));
        let mut plan = position("plan", PositionStatus::InProgress);
        plan.conversation = ConversationState::Recorded;
        app.on_detail_read(
            "a",
            1,
            DetailRead::Timeline(Ok(timeline("a", vec![plan], Some("plan #1")))),
        );
        app.on_detail_read(
            "a",
            1,
            DetailRead::Attempt {
                attempt_id: "act-plan".into(),
                from: 0,
                result: Ok(read(&["1", "2", "3"], 3, ExecutionEventsSource::Storage)),
            },
        );
        let attempts = app.detail().view("a").unwrap().attempts();
        assert!(attempts.get("act-plan").unwrap().from_record());
        assert!(!attempts.needs_read("act-plan", 1));

        app.on_stream(event(
            "e1",
            "a",
            2,
            RunnerState::Running,
            TaskEventKind::Created,
        ));
        let revision = app.list().selected().unwrap().revision;
        assert_eq!(revision, 2);
        let attempts = app.detail().view("a").unwrap().attempts();
        assert!(attempts.needs_read("act-plan", revision));
        assert_eq!(attempts.from("act-plan"), 3);
    }

    /// The same, as the cache sees it: the read from the runner continues the
    /// record and the reader keeps its entry — even a closed attempt is read
    /// again once, since only the runner's word ends the badge.
    #[test]
    fn a_live_read_after_the_record_keeps_the_place_and_ends_the_badge() {
        let mut attempts = Attempts::default();
        let mut stored = read(&["1", "2", "3"], 3, ExecutionEventsSource::Storage);
        stored.closed = true;
        attempts.apply("act-plan", 1, 0, Ok(stored));
        assert!(attempts.needs_read("act-plan", 2), "a record is read again");
        let transcript = attempts.get_mut("act-plan").unwrap().transcript_mut();
        transcript.set_viewport(10);
        transcript.to_bottom();
        transcript.line_up();
        assert_eq!(transcript.selected_entry().unwrap().as_str(), "2");

        attempts.apply(
            "act-plan",
            2,
            3,
            Ok(read(&["4"], 4, ExecutionEventsSource::Runner)),
        );
        let attempt = attempts.get("act-plan").unwrap();
        assert!(!attempt.from_record());
        assert_eq!(attempt.len(), 4);
        assert_eq!(attempt.transcript().selected_entry().unwrap().as_str(), "2");
    }
}

// ---------------------------------------------------------------------------
// The row of a permission denial that did not stop the step
// ---------------------------------------------------------------------------

fn ignored_denial(
    tool: &str,
    summary: &str,
    reason: Option<&str>,
    source: Option<(&str, &str)>,
) -> EventData {
    EventData::PermissionDeniedIgnored {
        session_id: "sess".to_string(),
        action_execution_id: Some("a1b2c3d4-0000".to_string()),
        tool_name: tool.to_string(),
        tool_use_id: "toolu_77".to_string(),
        summary: summary.to_string(),
        reason: reason.map(str::to_string),
        source: source.map(|(id, name)| narsor_protocol::chat::SubagentRef {
            id: id.to_string(),
            name: name.to_string(),
        }),
    }
}

fn ignored_denial_line(data: EventData) -> String {
    event_line(&Event::new("exec-1".to_string(), data, 1))
}

#[test]
fn ignored_denial_row_names_the_main_agent_or_the_subagent() {
    let main = ignored_denial_line(ignored_denial("Bash", "ls", None, None));
    let sub = ignored_denial_line(ignored_denial("Bash", "ls", None, Some(("t1", "reviewer"))));

    assert!(
        main.ends_with("refusal skipped · agent · Bash · ls"),
        "{main:?}"
    );
    assert!(
        sub.ends_with("refusal skipped · subagent reviewer · Bash · ls"),
        "{sub:?}"
    );
}

#[test]
fn ignored_denial_row_shows_the_source_before_a_cut_key_parameter() {
    let command = "x".repeat(500);
    let line = ignored_denial_line(ignored_denial(
        "Bash",
        &command,
        None,
        Some(("t1", "reviewer")),
    ));

    assert_eq!(line.lines().count(), 1);
    assert!(line.chars().count() < 200, "the key parameter is cut");
    assert!(line.ends_with('…'), "the cut is marked: {line:?}");
    let source_at = line.find("subagent reviewer").expect("source in row");
    let key_at = line.find("xxx").expect("key parameter in row");
    assert!(source_at < key_at, "source comes first: {line:?}");
}

#[test]
fn ignored_denial_row_is_one_line_without_control_characters() {
    let line = ignored_denial_line(ignored_denial(
        "Bash",
        "echo a\nb\u{1b}[31m\u{7}",
        Some("no\nway"),
        Some(("t1", "name\twith\ncontrol\u{7}")),
    ));

    assert_eq!(line.lines().count(), 1, "{line:?}");
    assert!(
        !line.chars().any(char::is_control),
        "control character in {line:?}"
    );
}

#[test]
fn ignored_denial_row_leaves_no_empty_separators_for_missing_parts() {
    let line = ignored_denial_line(ignored_denial("Bash", "", None, Some(("t1", "  "))));

    assert!(
        line.ends_with("refusal skipped · subagent · Bash"),
        "{line:?}"
    );
    assert!(!line.contains("()") && !line.contains("[]"), "{line:?}");
}

#[test]
fn ignored_denial_details_show_tool_ids_reason_and_the_full_input() {
    let command = format!("echo {}", "y".repeat(300));
    let event = Event::new(
        "exec-1".to_string(),
        ignored_denial("Bash", &command, Some("not allowed"), None),
        1,
    );

    let detail = event_detail_lines(&event).join("\n");

    for expected in ["Bash", "toolu_77", "a1b2c3d4-0000", "not allowed", &command] {
        assert!(detail.contains(expected), "{expected} missing in {detail}");
    }
}

/// The one icon of a row, worked out from the fields the server sends (the
/// state icons plan, U1, U3 and U4).
mod task_app_state_icons {
    use narsor::api::ApiClient;
    use narsor::tui::task_app::list::{state_icon, StateIcon};
    use narsor::tui::task_app::TaskApp;
    use narsor_engine::controller_protocol::TaskSummary;
    use narsor_engine::domain::ExecutionStatus;
    use narsor_engine::orchestration::{AttentionKind, QueueReason, RunnerState, TaskState};

    use super::task_app_support::{
        exhausted, interrupted, listing, queue_view, queued, task, titled, waiting,
        waiting_for_capacity, with_controller, with_runner,
    };

    fn app() -> TaskApp {
        TaskApp::new(
            ApiClient::new("127.0.0.1:9".parse().unwrap(), "token"),
            "local",
            None,
        )
    }

    fn running(id: &str) -> TaskSummary {
        with_controller(with_runner(
            task(id, "running", 1),
            ExecutionStatus::Running,
            "edit",
        ))
    }

    fn in_state(mut task: TaskSummary, state: TaskState) -> TaskSummary {
        task.state = state;
        task
    }

    fn offline(mut task: TaskSummary) -> TaskSummary {
        task.controller = None;
        task
    }

    #[test]
    fn a_running_task_is_running_and_a_problem_wins_over_it() {
        assert_eq!(state_icon(&running("a")), StateIcon::Running);
        let failing = waiting(running("a"), AttentionKind::FailedStep);
        assert_eq!(state_icon(&failing), StateIcon::Problem);
    }

    #[test]
    fn a_question_and_a_proposal_have_the_same_icon() {
        for kind in [AttentionKind::Question, AttentionKind::ConductorProposal] {
            assert_eq!(
                state_icon(&waiting(running("a"), kind)),
                StateIcon::NeedsReply,
                "{kind:?}"
            );
        }
    }

    #[test]
    fn a_finished_and_an_archived_task_have_different_icons() {
        let finished = in_state(running("a"), TaskState::Finished);
        let archived = in_state(running("a"), TaskState::Archived);
        assert_eq!(state_icon(&finished), StateIcon::Done);
        assert_eq!(state_icon(&archived), StateIcon::Archived);
        let left_over = waiting(archived, AttentionKind::Question);
        assert_eq!(state_icon(&left_over), StateIcon::Archived);
    }

    #[test]
    fn a_blocked_queue_and_a_running_task_without_a_controller_are_blocked() {
        let mut offline_queue = queued("a", 1);
        offline_queue.queue = Some(queue_view(QueueReason::ControllerOffline));
        assert_eq!(state_icon(&offline_queue), StateIcon::Blocked);
        assert_eq!(state_icon(&offline(running("a"))), StateIcon::Blocked);
        let plain = waiting_for_capacity(queued("a", 1), 1, 2, 2);
        assert_eq!(state_icon(&plain), StateIcon::Queued);
    }

    #[test]
    fn a_problem_or_a_question_wins_over_a_blocked_queue() {
        let failing = waiting(offline(running("a")), AttentionKind::Problem);
        assert_eq!(state_icon(&failing), StateIcon::Problem);
        let asking = waiting(offline(running("a")), AttentionKind::Question);
        assert_eq!(state_icon(&asking), StateIcon::NeedsReply);
    }

    #[test]
    fn a_task_being_provisioned_is_starting_not_queued() {
        let starting = with_controller(task("a", "provisioning", 1));
        assert_eq!(starting.state, TaskState::Queued);
        assert_eq!(state_icon(&starting), StateIcon::Starting);
    }

    #[test]
    fn an_automatic_resume_is_resuming_and_blocked_without_a_controller() {
        let planned = with_controller(interrupted("a", RunnerState::Running, 1, true));
        assert_eq!(state_icon(&planned), StateIcon::Resuming);
        assert_eq!(state_icon(&offline(planned)), StateIcon::Blocked);
    }

    #[test]
    fn a_resume_that_gave_up_is_a_problem() {
        let given_up = exhausted(
            with_controller(interrupted("a", RunnerState::Running, 6, false)),
            "could not resume automatically: pod evicted",
        );
        assert_eq!(state_icon(&given_up), StateIcon::Problem);
    }

    #[test]
    fn pausing_and_a_stop_by_hand_differ_and_a_policy_pause_is_running() {
        let pausing = in_state(
            with_controller(task("a", "pause_requested", 1)),
            TaskState::Paused,
        );
        assert_eq!(state_icon(&pausing), StateIcon::Pausing);
        let stopped = in_state(with_controller(task("a", "stopped", 1)), TaskState::Paused);
        assert_eq!(state_icon(&stopped), StateIcon::Stopped);
        let by_policy = in_state(
            with_controller(task("a", "pause_requested", 1)),
            TaskState::Running,
        );
        assert_eq!(state_icon(&by_policy), StateIcon::Running);
    }

    #[test]
    fn an_unknown_state_is_neutral() {
        let unknown = in_state(running("a"), TaskState::Unrecognized);
        assert_eq!(state_icon(&unknown), StateIcon::Unknown);
    }

    #[test]
    fn the_error_state_is_a_problem_without_an_attention_item() {
        let failed = in_state(running("a"), TaskState::Error);
        assert_eq!(state_icon(&failed), StateIcon::Problem);
    }

    #[test]
    fn every_icon_has_a_glyph_and_a_word_of_its_own() {
        let all = [
            StateIcon::New,
            StateIcon::Queued,
            StateIcon::Blocked,
            StateIcon::Starting,
            StateIcon::Running,
            StateIcon::Resuming,
            StateIcon::NeedsReply,
            StateIcon::Problem,
            StateIcon::Pausing,
            StateIcon::Stopped,
            StateIcon::Done,
            StateIcon::Archived,
            StateIcon::Unknown,
            StateIcon::Sending,
        ];
        for (index, icon) in all.iter().enumerate() {
            for other in &all[index + 1..] {
                assert_ne!(icon.glyph(), other.glyph(), "{icon:?} {other:?}");
                assert_ne!(icon.word(), other.word(), "{icon:?} {other:?}");
            }
        }
        assert_eq!(StateIcon::Running.word(), "running");
        assert_eq!(StateIcon::NeedsReply.word(), "awaiting input");
    }

    /// R13a: the counters count icons, and `Space` stops on the same rows.
    #[test]
    fn the_counters_and_space_follow_the_icon_of_the_row() {
        let mut app = app();
        let asking = titled(waiting(running("ask"), AttentionKind::Question), "asking");
        let failing = titled(in_state(running("err"), TaskState::Error), "failing");
        let left_over = titled(
            waiting(
                in_state(running("arc"), TaskState::Archived),
                AttentionKind::Problem,
            ),
            "archived",
        );
        let blocked_asking = titled(
            waiting(offline(running("blk")), AttentionKind::Question),
            "blocked asking",
        );
        let calm = titled(running("calm"), "calm");
        app.load(listing(
            vec![calm, left_over, asking, failing, blocked_asking],
            "c",
        ));
        let counters = app.list().counters();
        assert_eq!((counters.questions, counters.problems), (2, 1));

        let mut stops = Vec::new();
        for _ in 0..3 {
            assert!(app.list_mut().select_next_waiting());
            stops.push(app.list().selected_id().map(str::to_string).unwrap());
        }
        assert_eq!(stops, ["ask", "err", "blk"]);
    }

    /// R12b: `z` hides finished and archived tasks by state.
    #[test]
    fn z_hides_finished_and_archived_tasks() {
        let mut app = app();
        app.load(listing(
            vec![
                titled(in_state(running("a"), TaskState::Finished), "finished"),
                titled(in_state(running("b"), TaskState::Archived), "archived"),
                titled(running("c"), "running"),
            ],
            "c",
        ));
        app.list_mut().toggle_hide_done();
        assert_eq!(app.list().hidden_count(), 2);
        assert_eq!(app.list().visible_ids(), ["c"]);
    }

    /// R9–R12: the third line holds the step and never a word of
    /// the state.
    #[test]
    fn the_label_is_the_step_and_nothing_else() {
        let mut app = app();
        app.load(listing(
            vec![
                titled(running("a"), "stepping"),
                titled(waiting_for_capacity(queued("b", 2), 1, 2, 2), "waiting"),
                titled(in_state(running("c"), TaskState::Finished), "finished"),
                titled(in_state(running("d"), TaskState::Error), "failed"),
                titled(
                    in_state(with_controller(task("e", "stopped", 4)), TaskState::Paused),
                    "stopped",
                ),
            ],
            "c",
        ));
        let labels: Vec<String> = app.list().rows().into_iter().map(|row| row.label).collect();
        assert_eq!(labels, ["edit", "", "", "", ""]);
    }
}

/// *State*: the execution state of a task as `path: value` rows that fold,
/// unfold and keep their place across a new read.
mod task_app_state {
    use std::time::{Duration, Instant};

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use serde_json::{json, Value};

    use narsor::api::{ApiClient, ClientError};
    use narsor::tui::keymap::{self, Action, Context};
    use narsor::tui::task_app::tabs::state::State;
    use narsor::tui::task_app::tabs::READER_RETRY;
    use narsor::tui::task_app::{DetailTab, Focus, TaskApp};
    use narsor_engine::controller_protocol::TaskSummary;
    use narsor_engine::domain::ExecutionStatus;
    use narsor_protocol::controller::{
        ConversationUnavailableReason, ExecutionEventsSource, ExecutionState,
        ExecutionStateResponse, StateSection,
    };

    use super::task_app_support::{listing, task, titled, with_controller, with_runner};

    fn answer(variables: Value) -> ExecutionStateResponse {
        ExecutionStateResponse::Available {
            state: Box::new(ExecutionState {
                context: StateSection::Available {
                    value: json!({ "variables": variables }),
                },
                locals: StateSection::Available { value: json!({}) },
                conductor: StateSection::Absent {
                    message: "no conductor state".to_string(),
                },
            }),
            source: ExecutionEventsSource::Runner,
            read_at: "2026-11-22T10:00:00Z".parse().unwrap(),
        }
    }

    fn reader_starting() -> ExecutionStateResponse {
        ExecutionStateResponse::Unavailable {
            reason: ConversationUnavailableReason::ReaderStarting,
            message: "the reader is starting".to_string(),
        }
    }

    fn shown(variables: Value, width: usize, height: usize) -> State {
        let mut state = State::new();
        state.set_view(width, height);
        state.apply(Instant::now(), Ok(answer(variables)));
        state
    }

    fn texts(state: &State) -> Vec<String> {
        state
            .visible_lines()
            .into_iter()
            .map(|line| line.text)
            .collect()
    }

    #[test]
    fn a_tall_unfolded_value_scrolls_line_by_line_before_the_cursor_moves_to_the_next_row() {
        let plan = (1..=8)
            .map(|n| format!("l{n}"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut state = shown(json!({ "a": "x", "plan": plan, "z": "y" }), 40, 4);
        state.on_action(Action::Down);
        state.on_action(Action::Expand);
        let (a, plan, z) = (
            "context:variables:a",
            "context:variables:plan",
            "context:variables:z",
        );

        let steps = [
            (Action::Down, plan, "⌄ context:variables:plan:", "  l3"),
            (Action::Down, plan, "  l1", "  l4"),
            (Action::Down, plan, "  l2", "  l5"),
            (Action::Down, plan, "  l3", "  l6"),
            (Action::Down, plan, "  l4", "  l7"),
            (Action::Down, plan, "  l5", "  l8"),
            (Action::Down, z, "  l6", "· context:variables:z: y"),
            (Action::Up, plan, "  l5", "  l8"),
            (Action::Up, plan, "  l4", "  l7"),
            (Action::Up, plan, "  l3", "  l6"),
            (Action::Up, plan, "  l2", "  l5"),
            (Action::Up, plan, "  l1", "  l4"),
            (Action::Up, plan, "⌄ context:variables:plan:", "  l3"),
            (Action::Up, a, "· context:variables:a: x", "  l2"),
        ];
        for (index, (action, selected, first, last)) in steps.into_iter().enumerate() {
            state.on_action(action);
            let lines = texts(&state);
            assert_eq!(
                (
                    state.selected_path(),
                    lines.first().map(String::as_str),
                    lines.last().map(String::as_str)
                ),
                (Some(selected), Some(first), Some(last)),
                "step {index} ({action:?}): {lines:#?}"
            );
        }
    }

    #[test]
    fn enter_unfolds_a_multi_line_value_to_every_line_and_folds_it_again() {
        let mut state = shown(json!({ "plan": "first\nsecond\nthird" }), 60, 10);
        let folded = vec![
            "› context:variables:plan: first".to_string(),
            "· locals: {}".to_string(),
            "· conductor: (no conductor state)".to_string(),
        ];
        assert_eq!(texts(&state), folded);

        state.on_action(Action::Expand);
        assert_eq!(
            texts(&state)[..4],
            [
                "⌄ context:variables:plan:",
                "  first",
                "  second",
                "  third"
            ]
        );

        state.on_action(Action::Expand);
        assert_eq!(texts(&state), folded);
    }

    #[test]
    fn a_one_line_row_wider_than_the_tab_is_folded_and_clipped_and_a_short_one_is_not() {
        let long = "w".repeat(60);
        let state = shown(json!({ "a": "short", "long": long }), 40, 10);
        let lines = texts(&state);
        assert_eq!(lines[0], "· context:variables:a: short");
        assert!(
            lines[1].starts_with("› context:variables:long: www") && lines[1].ends_with('…'),
            "{lines:#?}"
        );
        assert_eq!(lines[1].chars().count(), 40);
    }

    #[test]
    fn a_new_read_keeps_unfolded_paths_that_remain_and_forgets_removed_ones() {
        let mut state = shown(json!({ "old": "c\nd", "plan": "a\nb", "z": "y" }), 40, 20);
        state.on_action(Action::Expand); // old
        state.on_action(Action::Down);
        state.on_action(Action::Expand); // plan
        state.on_action(Action::Top);

        state.apply(
            Instant::now(),
            Ok(answer(json!({ "plan": "a\nb", "z": "y" }))),
        );
        assert!(state.is_unfolded("context:variables:plan"));
        assert_eq!(
            state.selected_path(),
            Some("context:variables:plan"),
            "the cursor goes to the next row that is still there"
        );

        state.apply(
            Instant::now(),
            Ok(answer(json!({ "old": "c\nd", "plan": "a\nb" }))),
        );
        assert!(!state.is_unfolded("context:variables:old"), "forgotten");
        assert!(state.is_unfolded("context:variables:plan"));
    }

    #[test]
    // AE3.
    fn a_starting_reader_is_asked_again_after_a_pause_and_then_the_state_shows() {
        let mut state = State::new();
        let now = Instant::now();
        assert!(state.needs_read(now), "a tab never read wants a read");

        state.apply(now, Ok(reader_starting()));
        assert!(state.is_starting());
        assert!(!state.needs_read(now), "no read without a pause");
        assert!(state.needs_read(now + READER_RETRY));

        state.apply(now + READER_RETRY, Ok(answer(json!({ "a": "x" }))));
        assert!(!state.is_starting());
        assert_eq!(state.rows()[0].path, "context:variables:a");
        assert!(state.read_at().is_some());
        assert!(
            !state.needs_read(now + Duration::from_secs(3600)),
            "no read in the background"
        );
    }

    #[test]
    fn a_reread_asked_while_a_read_runs_is_not_lost() {
        let mut state = State::new();
        let now = Instant::now();
        state.begin_read();
        state.request_read();
        state.apply(now, Ok(answer(json!({ "a": "x" }))));
        assert!(
            state.needs_read(now),
            "the request made during the read stays"
        );

        state.begin_read();
        state.apply(now, Ok(answer(json!({ "a": "y" }))));
        assert!(!state.needs_read(now));
    }

    #[test]
    fn an_unfolded_wide_value_wraps_by_display_width() {
        let mut state = State::new();
        state.apply(
            Instant::now(),
            Ok(answer(json!({ "a": "漢字漢字漢字漢字" }))),
        );
        state.set_view(10, 20);
        state.on_action(Action::Expand);
        for line in state.visible_lines() {
            assert!(
                ratatui::text::Span::raw(line.text.as_str()).width() <= 10,
                "{:?}",
                line.text
            );
        }
    }

    #[test]
    fn an_unfolded_row_with_a_path_wider_than_the_view_still_shows_its_value() {
        let long = "a_very_long_variable_name_here";
        let mut state = shown(json!({ long: "VALUE" }), 20, 10);
        state.on_action(Action::Expand);
        let all = texts(&state);
        assert!(all.iter().any(|t| t.trim() == "VALUE"), "{all:?}");

        let tall = (1..=6)
            .map(|n| format!("l{n}"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut state = shown(json!({ long: tall }), 20, 4);
        state.on_action(Action::Expand);
        for _ in 0..12 {
            state.on_action(Action::Down);
        }
        let all = texts(&state);
        assert!(all.iter().any(|t| t == "  l6"), "{all:?}");
    }

    fn running(revision: u64) -> TaskSummary {
        let mut task = with_runner(
            with_controller(task("a", "running", 1)),
            ExecutionStatus::Running,
            "review",
        );
        task.revision = revision;
        titled(task, "NAR-12")
    }

    fn state_wanted(app: &TaskApp) -> bool {
        app.detail()
            .view("a")
            .expect("details")
            .state()
            .needs_read(Instant::now())
    }

    fn press(app: &mut TaskApp, code: KeyCode, modifiers: KeyModifiers) {
        app.on_key(KeyEvent::new(code, modifiers));
    }

    #[test]
    fn opening_the_tab_and_ctrl_r_read_the_state_and_a_new_revision_does_not() {
        let mut app = TaskApp::new(
            ApiClient::new("127.0.0.1:9".parse().unwrap(), "token"),
            "local",
            None,
        );
        app.load(listing(vec![running(1)], "c"));
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(app.focus(), Focus::Details);
        app.detail_mut().set_tab(DetailTab::Conductor);

        press(&mut app, KeyCode::Char(']'), KeyModifiers::NONE);
        assert_eq!(app.detail().tab(), DetailTab::State, "after Conductor");
        assert!(state_wanted(&app), "opening the tab reads");
        app.on_state_read("a", Ok(answer(json!({ "a": "x" }))));
        assert!(!state_wanted(&app));

        app.load(listing(vec![running(2)], "c"));
        assert!(!state_wanted(&app), "a new revision does not read");

        press(&mut app, KeyCode::Char('r'), KeyModifiers::CONTROL);
        assert!(state_wanted(&app), "Ctrl+R reads");
        app.on_state_read(
            "a",
            Err(ClientError::Degraded {
                code: "runner_timeout".to_string(),
                message: "runner nie odpowiada".to_string(),
                retry_after: None,
            }),
        );
        let state = app.detail().view("a").unwrap().state();
        assert_eq!(state.rows().len(), 3, "a 503 keeps the rows");
        assert!(state.failure().is_some());

        press(&mut app, KeyCode::Char(']'), KeyModifiers::NONE);
        assert_eq!(app.detail().tab(), DetailTab::Info, "before Info");
        press(&mut app, KeyCode::Char('r'), KeyModifiers::CONTROL);
        assert!(!state_wanted(&app), "Ctrl+R reads only on State");
    }

    #[test]
    fn ctrl_r_is_the_refresh_of_the_state_tab_in_the_details_and_in_help() {
        assert_eq!(keymap::check_consistency(keymap::BINDINGS), Ok(()));
        assert_eq!(
            keymap::key_of(Context::Details, Action::RereadState).as_deref(),
            Some("Ctrl+R")
        );
        assert!(keymap::help_content(
            keymap::Stack::layered(Context::Reading, Context::Details),
            Some(keymap::TabKeys::State),
            false,
            true,
        )
        .rows()
        .any(|row| row.keys == "Ctrl+R" && row.actions == [Action::RereadState]));
    }
}

/// The owner's catalogue in the interface: the notes, the questions, the
/// approval that runs, and the end of the program. The instance is the real
/// API; the container engine and the git host are fakes.
pub(crate) mod task_app_catalogue {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    use narsor::api::{ApiClient, BranchRead, BranchSource, ClientError};
    use narsor::tui::keymap::{Context, Stack};
    use narsor::tui::task_app::catalogue::CatalogueFocus;
    use narsor::tui::task_app::view_menu::MenuItem;
    use narsor::tui::task_app::{MainView, TaskApp};

    use super::task_app_support::{
        catalogue, catalogue_workflow, listing, queued, registry, repository, titled,
        with_owner_folder, with_workspaces, workspace,
    };
    use crate::catalogue_approval::{
        fetch_set, fill_with_set, workflow, Computer, Instance, SetRepository, TempDir, Write,
    };

    const DAY: Option<Duration> = Some(Duration::from_secs(24 * 3600));
    const ALWAYS: Option<Duration> = Some(Duration::ZERO);

    /// The interface on `computer`, with two tasks.
    pub fn app_on(computer: &Computer, interval: Option<Duration>) -> TaskApp {
        let api = ApiClient::new("127.0.0.1:9".parse().unwrap(), "token");
        let mut app =
            TaskApp::new(api, "local", None).with_catalogue(computer.client.clone(), interval);
        app.load(listing(
            vec![
                titled(queued("a", 1), "NAR-1"),
                titled(queued("b", 2), "NAR-2"),
            ],
            "c",
        ));
        app
    }

    pub fn press(app: &mut TaskApp, code: KeyCode) {
        app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
    }

    /// Applies outcomes until `is_done`. A job that runs does not end this.
    pub async fn until(app: &mut TaskApp, is_done: impl Fn(&TaskApp) -> bool) {
        while !is_done(app) {
            let next = tokio::time::timeout(Duration::from_secs(60), app.next_outcome());
            let outcome = next.await.expect("in time").expect("a job runs");
            app.on_outcome(outcome);
        }
    }

    /// `Alt` and the digit `key`: a view of the view menu.
    pub fn alt(app: &mut TaskApp, key: char) {
        let pressed = KeyEvent::new(KeyCode::Char(key), KeyModifiers::ALT);
        if let narsor::tui::task_app::Request::SwitchView(view) = app.on_key(pressed) {
            app.switch_view(view);
        }
    }

    /// *Catalogue*, the fifth view.
    pub fn open(app: &mut TaskApp) {
        alt(app, '5');
        assert!(app.catalogue_dialog().is_some());
    }

    pub async fn opened(app: &mut TaskApp) {
        open(app);
        app.drain_jobs().await;
    }

    /// `Tab` until the Actions panel has the focus.
    pub fn focus_actions(app: &mut TaskApp) {
        for _ in 0..3 {
            let dialog = app.catalogue_dialog().expect("the window");
            if dialog.question().is_some() || dialog.focus() == CatalogueFocus::Actions {
                return;
            }
            press(app, KeyCode::Tab);
        }
    }

    /// The row `label` of the Sets panel, and `Enter`: the Actions panel
    /// shows that source alone.
    pub async fn limit_to(app: &mut TaskApp, label: &str) {
        while app.catalogue_dialog().unwrap().focus() != CatalogueFocus::Sets {
            press(app, KeyCode::Tab);
        }
        let rows = app.catalogue_dialog().unwrap().sets();
        let index = rows.iter().position(|(row, _)| row == label);
        let index = index.unwrap_or_else(|| panic!("no row {label} in {rows:?}"));
        for _ in 0..rows.len() {
            press(app, KeyCode::Up);
        }
        for _ in 0..index {
            press(app, KeyCode::Down);
        }
        assert_eq!(
            app.catalogue_dialog().unwrap().selected_source(),
            Some(label)
        );
        press(app, KeyCode::Enter);
        app.drain_jobs().await;
    }

    fn labels(app: &TaskApp) -> Vec<String> {
        let chooser = app.catalogue_dialog().unwrap().chooser();
        chooser.items().iter().map(|it| it.label.clone()).collect()
    }

    /// The entry of the window whose label contains `label`, and `Enter`.
    pub fn choose(app: &mut TaskApp, label: &str) {
        focus_actions(app);
        let chooser = app.catalogue_dialog().expect("the window").chooser();
        let labels: Vec<&str> = chooser.items().iter().map(|it| it.label.as_str()).collect();
        let index = labels
            .iter()
            .position(|it| it.contains(label))
            .unwrap_or_else(|| panic!("no entry {label:?} in {labels:?}"));
        let selected = chooser.selected();
        for _ in index..selected {
            press(app, KeyCode::Up);
        }
        for _ in selected..index {
            press(app, KeyCode::Down);
        }
        press(app, KeyCode::Enter);
    }

    fn question(app: &TaskApp) -> Option<&str> {
        app.catalogue_dialog().and_then(|dialog| dialog.question())
    }

    fn said(app: &TaskApp) -> String {
        let latest = app.notifier().latest();
        latest.map(|it| it.text.clone()).unwrap_or_default()
    }

    /// An own workflow and a runtime, without a component that needs consent.
    pub fn fill(computer: &Computer) {
        computer.write("runtime/runtime-runner.yaml", "base: debian:trixie-slim\n");
        computer.write("workflows/wf.yaml", &workflow("wf", 1));
    }

    #[tokio::test]
    async fn a_start_tells_of_a_changed_folder_and_repeats_one_old_check() {
        let root = TempDir::new();
        let instance = Instance::start(root.0.join("server")).await;
        let computer = Computer::new(&root.0, "a", instance);
        fill(&computer);
        computer.approve_all().await;
        computer.write("workflows/wf.yaml", &workflow("wf", 2));
        let checks = computer.checks();

        let mut app = app_on(&computer, ALWAYS);
        app.start_catalogue();
        app.drain_jobs().await;
        assert_eq!(computer.checks(), checks + 1, "one check");
        let note = said(&app);
        assert!(note.contains("without an approval (workflow/wf)"), "{note}");

        app.open_new_task(catalogue(vec![]), registry(vec![]));
        let note = app.new_task_form().unwrap().folder_note().unwrap();
        assert!(note.contains("tasks use the approved catalogue"), "{note}");

        // The form that is open follows the folder.
        app.drain_jobs().await;
        computer.write("workflows/wf.yaml", &workflow("wf", 1));
        app.open_new_task(catalogue(vec![]), registry(vec![]));
        app.drain_jobs().await;
        assert_eq!(app.new_task_form().unwrap().folder_note(), None);

        // The check is new enough for the next start.
        let mut app = app_on(&computer, DAY);
        app.start_catalogue();
        app.drain_jobs().await;
        assert_eq!(computer.checks(), checks + 1);
    }

    #[tokio::test]
    async fn a_question_closes_only_when_what_it_shows_changes() {
        let root = TempDir::new();
        let instance = Instance::start(root.0.join("server")).await;
        let computer = Computer::new(&root.0, "a", instance.clone());
        fill(&computer);
        let mut app = app_on(&computer, None);
        opened(&mut app).await;
        choose(&mut app, "Approve");
        assert!(question(&app).is_some());
        let shown = app.catalogue_dialog().unwrap().text().to_string();
        assert!(shown.contains("new workflow/wf"), "{shown}");

        app.start_refresh();
        app.drain_jobs().await;
        assert!(question(&app).is_some(), "nothing changed");
        assert_eq!(app.catalogue_dialog().unwrap().text(), shown);

        computer.write("workflows/wf.yaml", &workflow("wf", 2));
        app.start_refresh();
        app.drain_jobs().await;
        assert_eq!(question(&app), None);
        assert!(said(&app).contains("the content changed"), "{}", said(&app));
        assert_eq!(computer.builds(), 0);

        choose(&mut app, "Approve");
        press(&mut app, KeyCode::Char('y'));
        app.drain_jobs().await;
        assert!(said(&app).contains("ersion 1"), "{}", said(&app));
        let files = instance.active().await.content.files;
        assert!(files.contains_key("workflows/wf.yaml"));
    }

    #[tokio::test]
    async fn a_content_that_changes_after_the_last_read_is_not_approved() {
        let root = TempDir::new();
        let instance = Instance::start(root.0.join("server")).await;
        let computer = Computer::new(&root.0, "a", instance);
        fill(&computer);
        let mut app = app_on(&computer, None);
        opened(&mut app).await;
        choose(&mut app, "Approve");
        computer.write("workflows/wf.yaml", &workflow("wf", 2));
        press(&mut app, KeyCode::Char('y'));
        app.drain_jobs().await;
        assert_eq!(computer.builds(), 0);
        assert!(computer.overview().await.active.is_none());
        let text = app.catalogue_dialog().unwrap().text();
        assert!(text.contains("The action did not finish"), "{text}");
    }

    #[tokio::test]
    async fn one_approval_runs_at_a_time_and_quitting_asks_before_it_stops_the_build() {
        let root = TempDir::new();
        let instance = Instance::start(root.0.join("server")).await;
        let computer = Computer::new(&root.0, "a", instance);
        fill(&computer);
        computer.hold_builds(true);
        let mut app = app_on(&computer, None);
        opened(&mut app).await;
        choose(&mut app, "Approve");
        press(&mut app, KeyCode::Char('y'));
        let shows_output = |app: &TaskApp| {
            let dialog = app.catalogue_dialog();
            dialog.is_some_and(|dialog| dialog.text().contains("Step 1"))
        };
        until(&mut app, shows_output).await;

        // While it runs the window offers only its cancellation.
        alt(&mut app, '1');
        assert!(app.is_approving(), "leaving the view does not stop it");
        open(&mut app);
        let items = app.catalogue_dialog().unwrap().chooser().items();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].label, "Cancel the approval");

        press(&mut app, KeyCode::Char('q'));
        press(&mut app, KeyCode::Char('q'));
        assert!(!app.should_quit(), "it asks first");
        press(&mut app, KeyCode::Char('n'));
        assert!(app.overlay().is_none() && !app.should_quit());
        press(&mut app, KeyCode::Char('q'));
        press(&mut app, KeyCode::Char('q'));
        press(&mut app, KeyCode::Char('y'));
        assert!(app.should_quit());

        let result = app.stop_catalogue().await.expect("an approval ran");
        assert!(result.contains("ancel"), "{result}");
        assert_eq!(computer.builds(), 1);
        let overview = computer.overview().await;
        assert!(overview.active.is_none() && overview.unsent.is_none());
    }

    #[tokio::test]
    async fn the_question_to_quit_closes_when_the_approval_ends() {
        let root = TempDir::new();
        let instance = Instance::start(root.0.join("server")).await;
        let computer = Computer::new(&root.0, "a", instance);
        fill(&computer);
        computer.hold_builds(true);
        let mut app = app_on(&computer, None);
        opened(&mut app).await;
        choose(&mut app, "Approve");
        press(&mut app, KeyCode::Char('y'));
        press(&mut app, KeyCode::Char('q'));
        press(&mut app, KeyCode::Char('q'));
        assert!(app.overlay().is_some());
        computer.hold_builds(false);
        app.drain_jobs().await;
        assert!(app.overlay().is_none() && !app.should_quit());
        assert!(computer.overview().await.active.is_some());
    }

    #[tokio::test]
    async fn a_slow_git_host_blocks_no_key() {
        let root = TempDir::new();
        let instance = Instance::start(root.0.join("server")).await;
        let set = SetRepository::new(&root.0);
        let url = "https://narsor.example.com";
        let computer = Computer::at(&root.0, "a", url, instance, Some(set.clone()));
        fill_with_set(&computer);
        let mut app = app_on(&computer, None);
        opened(&mut app).await;
        choose(&mut app, "Consent: fetch");
        assert!(
            question(&app).unwrap().contains("team"),
            "{:?}",
            question(&app)
        );
        press(&mut app, KeyCode::Char('y'));
        app.drain_jobs().await;

        {
            let _host = set.hold();
            choose(&mut app, "Check for new versions");
            alt(&mut app, '1');
            press(&mut app, KeyCode::Down);
            assert_eq!(app.list().selected_id().unwrap().to_string(), "b");
            assert!(app.has_running(), "the check waits for the host");
        }
        app.drain_jobs().await;
        assert_eq!(set.fetches(), 1);
    }

    /// AE12.
    #[tokio::test]
    async fn a_new_set_version_waits_for_the_owner_and_never_becomes_active_alone() {
        let root = TempDir::new();
        let instance = Instance::start(root.0.join("server")).await;
        let set = SetRepository::new(&root.0);
        let url = "https://narsor.example.com";
        let computer = Computer::at(&root.0, "a", url, instance.clone(), Some(set.clone()));
        fill_with_set(&computer);
        fetch_set(&computer).await;
        computer.approve_all().await;
        let approved = instance.active().await;

        crate::catalogue_approval::write(&set.dir, "flows/review.yaml", &workflow("review", 2));
        set.commit();
        assert_eq!(instance.active().await, approved);

        let mut app = app_on(&computer, ALWAYS);
        app.start_catalogue();
        app.drain_jobs().await;
        assert!(said(&app).contains("new versions"), "{}", said(&app));
        assert_eq!(instance.active().await, approved);

        // S1: a part that is left out is not a part of the question.
        opened(&mut app).await;
        focus_actions(&mut app);
        let shown = app.catalogue_dialog().unwrap().text().to_string();
        assert!(shown.contains("review"), "{shown}");
        choose(&mut app, "[x] new versions for");
        app.drain_jobs().await;
        choose(&mut app, "[x] ");
        app.drain_jobs().await;
        let labels = app.catalogue_dialog().unwrap().chooser().items().iter();
        assert_eq!(labels.filter(|it| it.label.starts_with("[ ]")).count(), 2);
    }

    #[tokio::test]
    async fn a_finished_version_is_offered_again_and_the_previous_one_can_be_restored() {
        let root = TempDir::new();
        let instance = Instance::start(root.0.join("server")).await;
        let computer = Computer::new(&root.0, "a", instance.clone());
        fill(&computer);
        computer.approve_all().await;
        computer.write("workflows/wf.yaml", &workflow("wf", 2));
        *instance.next_write.lock().unwrap() = Write::IsNotReceived;
        let mut app = app_on(&computer, None);
        opened(&mut app).await;
        choose(&mut app, "Approve");
        press(&mut app, KeyCode::Char('y'));
        app.drain_jobs().await;
        let builds = computer.builds();

        choose(&mut app, "Send the finished version");
        assert!(question(&app).is_some());
        press(&mut app, KeyCode::Char('y'));
        app.drain_jobs().await;
        assert_eq!(computer.builds(), builds, "no second build");
        assert_eq!(computer.overview().await.active.unwrap().number, 2);

        choose(&mut app, "Restore the previous version");
        app.drain_jobs().await;
        assert!(question(&app).unwrap().contains("version 1"));
        press(&mut app, KeyCode::Char('y'));
        app.drain_jobs().await;
        assert_eq!(computer.overview().await.active.unwrap().number, 3);
    }

    #[tokio::test]
    async fn a_second_computer_downloads_merges_and_closes_a_conflict() {
        let root = TempDir::new();
        let instance = Instance::start(root.0.join("server")).await;
        let a = Computer::new(&root.0, "a", instance.clone());
        fill(&a);
        a.approve_all().await;
        let b = Computer::new(&root.0, "b", instance);
        let mut app = app_on(&b, None);
        opened(&mut app).await;
        choose(&mut app, "Download the approved catalogue");
        app.drain_jobs().await;
        assert!(b.folder.join("workflows/wf.yaml").is_file());

        a.write("workflows/wf.yaml", &workflow("wf", 2));
        a.approve_all().await;
        b.write("workflows/wf.yaml", &workflow("wf", 3));
        // Back in the view, a read shows what changed.
        alt(&mut app, '1');
        opened(&mut app).await;
        choose(&mut app, "Merge the newer version");
        press(&mut app, KeyCode::Char('y'));
        app.drain_jobs().await;
        let own = std::fs::read_to_string(b.folder.join("workflows/wf.yaml")).unwrap();
        assert_eq!(own, workflow("wf", 3), "the own file stays");
        choose(&mut app, "Approve");
        assert_eq!(question(&app), None, "not with an open conflict");

        choose(&mut app, "Resolve");
        let text = app.catalogue_dialog().unwrap().text();
        for side in ["before both changes", "your folder", "the active version"] {
            assert!(text.contains(side), "{side}:\n{text}");
        }
        press(&mut app, KeyCode::Char('y'));
        app.drain_jobs().await;
        choose(&mut app, "Approve");
        assert!(question(&app).is_some());
    }

    /// R8: without a limit, the Actions panel has the entries of the view
    /// before the panels, in the same order.
    #[tokio::test]
    async fn every_action_of_the_old_view_is_in_the_actions_panel() {
        let root = TempDir::new();
        let instance = Instance::start(root.0.join("server")).await;
        // A conflict of the own folder with a newer active version.
        let a = Computer::new(&root.0, "a", instance.clone());
        fill(&a);
        a.approve_all().await;
        let b = Computer::new(&root.0, "b", instance);
        b.client.download().await.unwrap();
        a.write("workflows/wf.yaml", &workflow("wf", 2));
        a.approve_all().await;
        b.write("workflows/wf.yaml", &workflow("wf", 3));
        b.client.merge().await.unwrap();
        // A new commit of a set, fetched, next to a change of the folder.
        let (_instance, _set, c) = own_and_set_changed(&root).await;
        let empty = Computer::new(&root.0, "d", Instance::start(root.0.join("d")).await);
        let cases: [(&str, &Computer, &[&str]); 3] = [
            (
                "conflict",
                &b,
                &[
                    "Resolve workflow/wf",
                    "Approve",
                    "[x] own folder",
                    "Check for new versions",
                    "Restore the previous version",
                ],
            ),
            (
                "set",
                &c,
                &[
                    "Approve",
                    "[x] own folder",
                    "[x] set 'team'",
                    "[x] new versions for runtime-runner",
                    "Skip these versions for runtime-runner",
                    "Check for new versions",
                    "Restore the previous version",
                ],
            ),
            ("no folder", &empty, &["Create an example"]),
        ];

        for (case, computer, expected) in cases {
            let mut app = app_on(computer, None);
            opened(&mut app).await;

            let dialog = app.catalogue_dialog().unwrap();
            assert_eq!(dialog.focus(), CatalogueFocus::Sets, "{case}");
            assert_eq!(labels(&app), *expected, "{case}");
        }
    }

    /// AE11, and the edits of repositories that need the folder (R18).
    #[tokio::test]
    async fn an_example_makes_the_folder_and_then_repositories_can_be_edited() {
        let root = TempDir::new();
        let instance = Instance::start(root.0.join("server")).await;
        let computer = Computer::new(&root.0, "a", instance);
        let mut app = app_on(&computer, None);
        app.open_repositories(registry(vec![]));
        press(&mut app, KeyCode::Char('a'));
        assert!(app.repositories().unwrap().form().is_none());
        assert_eq!(app.key_context(), Context::Repositories.into());

        opened(&mut app).await;
        choose(&mut app, "Create an example");
        app.drain_jobs().await;
        let text = app.catalogue_dialog().unwrap().text();
        assert!(text.contains("approve it here"), "{text}");
        alt(&mut app, '4');

        assert_eq!(
            app.key_context(),
            Stack::layered(Context::RepositoryEdits, Context::Repositories)
        );
        for _ in 0..2 {
            press(&mut app, KeyCode::Char('a'));
            press(&mut app, KeyCode::Enter);
            for character in "docs".chars() {
                press(&mut app, KeyCode::Char(character));
            }
            press(&mut app, KeyCode::Down);
            app.on_paste("https://git.example.com/docs.git");
            for _ in 0..10 {
                let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
                let request = app.on_key(enter);
                app.perform(request).await;
            }
            assert!(computer.folder.join("repositories/docs.yaml").is_file());
            if app.repositories().unwrap().form().is_none() {
                assert!(said(&app).contains("approve it"), "{}", said(&app));
            }
        }
        let form = app.repositories().unwrap().form().expect("still open");
        let error = form.fields_of(0)[0].error();
        assert!(error.is_some_and(|it| it.contains("already")), "{error:?}");
    }

    /// A server that must not be asked.
    #[derive(Default)]
    struct Asked(Mutex<Vec<String>>);

    impl BranchSource for Asked {
        fn read_branches(&self, id: &str) -> BranchRead {
            self.0.lock().unwrap().push(id.to_string());
            Box::pin(async { Err(ClientError::NotFound) })
        }
    }

    #[tokio::test]
    async fn the_branches_of_a_set_repository_are_listed_by_this_computer() {
        let root = TempDir::new();
        let instance = Instance::start(root.0.join("server")).await;
        let set = SetRepository::new(&root.0);
        crate::catalogue_approval::write(
            &set.dir,
            "narsor-set.yaml",
            "name: Team tools\nworkflows: [flows/review.yaml]\ncomponents: [components/lint]\n\
             repositories: [repositories/api.yaml]\n",
        );
        // Nothing listens there, so git ends at once.
        crate::catalogue_approval::write(
            &set.dir,
            "repositories/api.yaml",
            "name: API\nprovider: git\nremote: https://127.0.0.1:1/api.git\n",
        );
        set.commit();
        let url = "https://narsor.example.com";
        let computer = Computer::at(&root.0, "a", url, instance, Some(set));
        fill_with_set(&computer);
        fetch_set(&computer).await;
        computer.approve_all().await;

        let server = Arc::new(Asked::default());
        let mut app = app_on(&computer, None).with_branch_source(server.clone());
        let workflows = catalogue(vec![with_workspaces(
            catalogue_workflow("build", "Builds.", vec![]),
            vec![workspace("code", None)],
        )]);
        let entry = repository("team/api", "https://127.0.0.1:1/api.git");
        let request = app.open_new_task(workflows, registry(vec![entry]));
        app.perform(request).await;
        assert!(
            server.0.lock().unwrap().is_empty(),
            "the server is not asked"
        );
        let said = said(&app);
        assert!(
            said.contains("branches of the repository team/api"),
            "{said}"
        );
        assert!(!said.contains("no catalog set"), "git was asked: {said}");
    }

    /// AE1.
    #[tokio::test]
    async fn alt_5_opens_the_catalogue_only_with_a_client() {
        let api = ApiClient::new("127.0.0.1:9".parse().unwrap(), "token");
        let mut without = TaskApp::new(api, "local", None);
        let api = ApiClient::new("127.0.0.1:9".parse().unwrap(), "token");
        let mut with = with_owner_folder(TaskApp::new(api, "local", None));

        for (app, is_listed) in [(&mut without, false), (&mut with, true)] {
            app.on_key(KeyEvent::new(KeyCode::Char('0'), KeyModifiers::ALT));
            let mut listed = Vec::new();
            for _ in 0..MenuItem::ALL.len() {
                listed.extend(app.view_menu().selected());
                press(app, KeyCode::Down);
            }
            press(app, KeyCode::Esc);
            assert!(listed.contains(&MenuItem::View(MainView::Repositories)));
            assert_eq!(
                listed.contains(&MenuItem::View(MainView::Catalogue)),
                is_listed
            );
            alt(app, '5');
            assert_eq!(app.catalogue_dialog().is_some(), is_listed);
            let want = if is_listed {
                MainView::Catalogue
            } else {
                MainView::Tasks
            };
            assert_eq!(app.main_view(), want);
        }
    }

    #[tokio::test]
    async fn the_catalogue_view_comes_back_as_it_was_left() {
        let root = TempDir::new();
        let instance = Instance::start(root.0.join("server")).await;
        let computer = Computer::new(&root.0, "a", instance);
        fill(&computer);
        let mut app = app_on(&computer, None);
        opened(&mut app).await;
        choose(&mut app, "Approve");
        let asked = question(&app).map(str::to_string);
        assert!(asked.is_some());

        alt(&mut app, '4');
        assert!(app.catalogue_dialog().is_none());
        alt(&mut app, '5');
        app.drain_jobs().await;

        assert_eq!(question(&app).map(str::to_string), asked);
    }

    #[tokio::test]
    async fn tab_moves_the_focus_through_sets_details_and_actions_and_back() {
        let root = TempDir::new();
        let instance = Instance::start(root.0.join("server")).await;
        let computer = Computer::new(&root.0, "a", instance);
        fill(&computer);
        let mut app = app_on(&computer, None);
        opened(&mut app).await;
        let focus = |app: &TaskApp| app.catalogue_dialog().unwrap().focus();
        use CatalogueFocus::{Actions, Details, Sets};

        let mut seen = vec![focus(&app)];
        for code in [KeyCode::Tab; 3].into_iter().chain([KeyCode::BackTab; 3]) {
            press(&mut app, code);
            seen.push(focus(&app));
        }
        press(&mut app, KeyCode::BackTab);
        press(&mut app, KeyCode::BackTab);
        let in_details = focus(&app);
        press(&mut app, KeyCode::Esc);

        assert_eq!(seen, [Sets, Details, Actions, Sets, Actions, Details, Sets]);
        assert_eq!((in_details, focus(&app)), (Details, Sets));
    }

    /// AE5.
    #[tokio::test]
    async fn the_details_follow_the_operation_only_while_the_actions_have_the_focus() {
        let root = TempDir::new();
        let instance = Instance::start(root.0.join("server")).await;
        let computer = Computer::new(&root.0, "a", instance);
        fill(&computer);
        computer.hold_builds(true);
        let mut app = app_on(&computer, None);
        opened(&mut app).await;
        choose(&mut app, "Approve");
        press(&mut app, KeyCode::Char('y'));
        let text = |app: &TaskApp| app.catalogue_dialog().unwrap().text().to_string();
        until(&mut app, |app| text(app).contains("Step 1")).await;

        press(&mut app, KeyCode::Tab);
        let on_sets = text(&app);
        press(&mut app, KeyCode::BackTab);
        let on_actions = text(&app);
        computer.hold_builds(false);
        app.drain_jobs().await;

        assert!(
            on_sets.starts_with("local") && on_sets.contains("Folder:"),
            "{on_sets}"
        );
        assert!(!on_sets.contains("Step 1"), "{on_sets}");
        assert!(on_actions.contains("The approval runs"), "{on_actions}");
    }

    /// A computer with the set `team` approved, then a change of its own
    /// workflow and a new commit of the set, both fetched.
    async fn own_and_set_changed(root: &TempDir) -> (Arc<Instance>, Arc<SetRepository>, Computer) {
        let instance = Instance::start(root.0.join("server")).await;
        let set = SetRepository::new(&root.0);
        let url = "https://narsor.example.com";
        let computer = Computer::at(&root.0, "a", url, instance.clone(), Some(set.clone()));
        fill_with_set(&computer);
        fetch_set(&computer).await;
        computer.approve_all().await;
        computer.write("workflows/build.yaml", &workflow("build", 2));
        crate::catalogue_approval::write(&set.dir, "flows/review.yaml", &workflow("review", 2));
        set.commit();
        computer
            .client
            .check(narsor_catalog_client::Prompts::Never)
            .await
            .unwrap();
        (instance, set, computer)
    }

    /// AE2.
    #[tokio::test]
    async fn approving_one_set_keeps_the_own_catalogue_as_approved() {
        let root = TempDir::new();
        let (instance, _set, computer) = own_and_set_changed(&root).await;
        let before = instance.active().await.content;
        let mut app = app_on(&computer, None);
        opened(&mut app).await;

        limit_to(&mut app, "team").await;
        choose(&mut app, "Approve team");
        press(&mut app, KeyCode::Char('y'));
        app.drain_jobs().await;

        let after = instance.active().await.content;
        let build = "workflows/build.yaml";
        assert_eq!(
            after.files[build], before.files[build],
            "the own item stays"
        );
        let review = "sets/team/workflows/review.yaml";
        assert_ne!(
            after.files[review], before.files[review],
            "the set's change is in"
        );
    }

    /// AE3, and the check of the set alone.
    #[tokio::test]
    async fn esc_removes_the_limit_and_the_panel_checks_only_its_set() {
        let root = TempDir::new();
        let (_instance, set, computer) = own_and_set_changed(&root).await;
        let mut app = app_on(&computer, None);
        opened(&mut app).await;
        let title = |app: &TaskApp| app.catalogue_dialog().unwrap().actions_title();
        let fetched = set.fetched_sets().len();

        limit_to(&mut app, "team").await;
        let limited = (title(&app), labels(&app));
        choose(&mut app, "Check team for new versions");
        app.drain_jobs().await;
        press(&mut app, KeyCode::Esc);
        app.drain_jobs().await;

        assert!(limited.0.contains("team"), "{}", limited.0);
        assert!(
            !limited
                .1
                .iter()
                .any(|label| label == "Check for new versions"),
            "{:?}",
            limited.1
        );
        assert_eq!(set.fetched_sets()[fetched..], ["team"]);
        assert!(said(&app).contains("team"), "{}", said(&app));
        assert!(!title(&app).contains("team"), "{}", title(&app));
        let all = labels(&app);
        assert!(
            all.iter().any(|label| label == "Check for new versions"),
            "{all:?}"
        );
        assert!(all.iter().any(|label| label == "Approve"), "{all:?}");
    }

    /// A limit to a source without news does not hide the news of another
    /// source from the marker of the view menu.
    #[tokio::test]
    async fn the_view_menu_marks_the_news_of_a_set_while_the_actions_show_local() {
        let root = TempDir::new();
        let instance = Instance::start(root.0.join("server")).await;
        let set = SetRepository::new(&root.0);
        let url = "https://narsor.example.com";
        let computer = Computer::at(&root.0, "a", url, instance, Some(set.clone()));
        fill_with_set(&computer);
        fetch_set(&computer).await;
        computer.approve_all().await;
        crate::catalogue_approval::write(&set.dir, "flows/review.yaml", &workflow("review", 2));
        set.commit();
        let prompts = narsor_catalog_client::Prompts::Never;
        computer.client.check(prompts).await.unwrap();
        let mut app = app_on(&computer, None);
        opened(&mut app).await;

        limit_to(&mut app, "local").await;
        app.open_view_menu(MenuItem::View(MainView::Catalogue));

        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        terminal
            .draw(|frame| {
                let styles = narsor::tui::style::Styles::new(false);
                let now = std::time::Instant::now();
                narsor::tui::task_app::layout::render(frame, &mut app, &styles, now)
            })
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        let rows: Vec<String> = buffer
            .content()
            .chunks(100)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect())
            .collect();
        let item = rows.iter().skip(1).find(|row| row.contains("Catalogue"));
        let item = item.unwrap_or_else(|| panic!("no Catalogue item: {rows:#?}"));
        assert!(item.contains("!"), "{rows:#?}");
    }

    #[tokio::test]
    async fn a_removed_set_can_be_approved_away_but_not_checked() {
        let root = TempDir::new();
        let (_instance, _set, computer) = own_and_set_changed(&root).await;
        // No own item names the set any more, then the set goes.
        computer.write(
            "runtime/runtime-runner.yaml",
            "base: debian:trixie-slim\ncomponents: [tool]\n",
        );
        computer.approve_all().await;
        computer.write("catalog-sets.yaml", "sets: {}\n");
        let mut app = app_on(&computer, None);
        opened(&mut app).await;

        limit_to(&mut app, "team").await;

        let items = app.catalogue_dialog().unwrap().chooser().items();
        let find = |label: &str| items.iter().find(|it| it.label == label).expect(label);
        let check = find("Check team for new versions");
        assert!(check.unavailable.is_some(), "{check:?}");
        assert_eq!(find("Approve team").unavailable, None);
    }

    /// R10: an open conflict of the own folder stops the approval of one set
    /// too.
    #[tokio::test]
    async fn a_limited_approval_keeps_the_blockers_of_its_selection() {
        let root = TempDir::new();
        let (instance, set, a) = own_and_set_changed(&root).await;
        let b = Computer::at(
            &root.0,
            "b",
            "https://narsor.example.com",
            instance,
            Some(set),
        );
        b.client.download().await.unwrap();
        fetch_set(&b).await;
        b.write("workflows/build.yaml", &workflow("build", 3));
        b.approve_all().await;
        a.client.merge().await.unwrap();
        let mut app = app_on(&a, None);
        opened(&mut app).await;

        limit_to(&mut app, "team").await;

        let items = app.catalogue_dialog().unwrap().chooser().items();
        let approve = items.iter().find(|it| it.label == "Approve team");
        let reason = approve.and_then(|it| it.unavailable.as_deref());
        assert!(
            reason.is_some_and(|it| it.contains("resolve each conflict first")),
            "{approve:?}"
        );
    }

    #[tokio::test]
    async fn esc_on_the_catalogue_opens_the_view_menu_and_in_a_question_answers_no() {
        let root = TempDir::new();
        let instance = Instance::start(root.0.join("server")).await;
        let computer = Computer::new(&root.0, "a", instance);
        fill(&computer);
        let mut app = app_on(&computer, None);
        opened(&mut app).await;

        press(&mut app, KeyCode::Esc);
        assert_eq!(
            app.view_menu().selected(),
            Some(MenuItem::View(MainView::Catalogue))
        );
        press(&mut app, KeyCode::Esc);
        choose(&mut app, "Approve");
        assert!(question(&app).is_some());
        press(&mut app, KeyCode::Esc);

        assert!(question(&app).is_none());
        assert!(!app.view_menu().is_open());
        press(&mut app, KeyCode::Char('?'));
        assert!(app.is_help_open());
    }
}
