//! The panel of the conversation: the forms the server offers, `PageDown` /
//! `PageUp` to step through them, the drafts that stay, the free message to the agent.
//!
//! Tasks are built by hand with the offer of forms the server would put on
//! them (`with_panel`), and the application takes them with `TaskApp::load`.

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::backend::TestBackend;
use ratatui::Terminal;
use serde_json::{json, Value};

use narsor::api::{ApiClient, ClientError};
use narsor::tui::chooser::Submission;
use narsor::tui::style::Styles;
use narsor::tui::task_app::actions::{ActionSend, Overlay};
use narsor::tui::task_app::detail::DetailRead;
use narsor::tui::task_app::notify::Severity;
use narsor::tui::task_app::panel::{Submit, WaitingPanel};
use narsor::tui::task_app::{layout, Request, TaskApp};
use narsor_engine::controller_protocol::{
    PanelChoice, PanelForm, PanelFormKind, TaskActionId, TaskSummary,
};
use narsor_engine::domain::ExecutionStatus;
use narsor_engine::orchestration::{AttentionKind, OwnerCommand};
use narsor_protocol::api::{
    PermissionDecisionKindDto, ENTRY_LIMIT_CONTINUE, ENTRY_LIMIT_DECISION_FIELD,
    ENTRY_LIMIT_RESET_COUNTER,
};
use narsor_protocol::panel::{PanelContextLine, PanelEntry, PanelPlan};

use crate::task_app_support;

use task_app_support::{
    listing, task, timeline, titled, waiting_on, with_controller, with_panel, with_pending,
    with_runner,
};

fn app() -> TaskApp {
    TaskApp::new(
        ApiClient::new("127.0.0.1:9".parse().unwrap(), "token"),
        "local",
        None,
    )
}

fn key(app: &mut TaskApp, code: KeyCode) -> Request {
    app.on_key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn typed(app: &mut TaskApp, text: &str) {
    for character in text.chars() {
        key(app, KeyCode::Char(character));
    }
}

fn running() -> TaskSummary {
    with_runner(
        with_controller(task("a", "running", 1)),
        ExecutionStatus::InputNeeded,
        "review_scope",
    )
}

fn question() -> Value {
    json!({
        "execution_id": "exec-1",
        "state_id": "review_scope",
        "action_execution_id": "act-7",
        "instruction": "Która wersja API?",
        "fields": [{ "name": "answer", "type": "text", "required": true }],
        "continuation": "resume_agent",
        "episode": "ep-q",
        "requested_at": "2026-10-09T11:54:00Z"
    })
}

fn asking() -> TaskSummary {
    with_panel(with_pending(running(), question()))
}

/// An app whose only task is `task`, with the panel open on it.
fn opened(task: TaskSummary) -> TaskApp {
    let mut app = app();
    app.load(listing(vec![titled(task, "NAR-12")], "c"));
    key(&mut app, KeyCode::Char(' '));
    key(&mut app, KeyCode::Enter);
    app
}

fn shown(app: &TaskApp) -> Option<PanelFormKind> {
    app.detail().view("a")?.waiting().active_form()
}

fn screen(app: &mut TaskApp, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
    terminal
        .draw(|frame| layout::render(frame, app, &Styles::new(true), Instant::now()))
        .expect("draw");
    let buffer = terminal.backend().buffer();
    buffer
        .content()
        .chunks(usize::from(width))
        .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn an_agents_question_opens_the_answer_and_the_page_keys_go_round_the_forms() {
    let mut app = opened(asking());
    assert!(app.panel_focused());
    assert_eq!(shown(&app), Some(PanelFormKind::Answer));

    key(&mut app, KeyCode::PageDown);
    assert_eq!(shown(&app), Some(PanelFormKind::Chat));
    assert!(app.panel_focused(), "PageDown does not leave the panel");

    key(&mut app, KeyCode::PageDown);
    assert_eq!(shown(&app), Some(PanelFormKind::Answer));

    key(&mut app, KeyCode::PageUp);
    assert_eq!(shown(&app), Some(PanelFormKind::Chat));
}

fn permission_wait() -> TaskSummary {
    let mut form = question();
    form["continuation"] = json!("resolve_permission");
    form["permission"] = json!({ "denials": [{
        "tool_name": "Bash",
        "tool_use_id": "t1",
        "input": { "command": "cargo test" },
        "cwd": "/tmp/task",
        "reason_type": "asyncAgent",
        "reason": "This command requires approval."
    }] });
    form["agent_harness"] = json!("claude-code");
    form["agent_session_id"] = json!("s1");
    with_panel(with_pending(running(), form))
}

fn output_wait() -> TaskSummary {
    let mut form = question();
    form["continuation"] = json!("resolve_output");
    form["outputs"] = json!([{ "label": "go" }, { "label": "stop" }]);
    with_panel(with_pending(running(), form))
}

#[test]
fn the_first_line_names_the_kinds_of_reply_in_the_servers_order() {
    let cases = [
        (asking(), PanelFormKind::Answer, "Answer  Chat"),
        (
            permission_wait(),
            PanelFormKind::Permission,
            "Permission  Chat",
        ),
        (output_wait(), PanelFormKind::Action, "Chat  Action"),
    ];
    for (task, opens, titles) in cases {
        let mut app = opened(task);
        assert_eq!(shown(&app), Some(opens));
        for _ in 0..2 {
            let drawn = screen(&mut app, 120, 40);
            assert!(drawn.contains(titles), "{drawn}");
            assert!(!drawn.contains("Esc toggles"), "{drawn}");
            assert!(!drawn.contains("1/2") && !drawn.contains("2/2"), "{drawn}");
            key(&mut app, KeyCode::PageDown);
        }
    }
}

#[test]
fn the_page_keys_switch_from_a_text_field_and_the_draft_stays() {
    let mut app = opened(asking());
    key(&mut app, KeyCode::PageDown);
    assert_eq!(shown(&app), Some(PanelFormKind::Chat));
    typed(&mut app, "pisze");
    assert!(app.detail().view("a").unwrap().waiting().is_typing());

    key(&mut app, KeyCode::PageUp);
    assert_eq!(shown(&app), Some(PanelFormKind::Answer));
    assert_eq!(
        app.detail().view("a").unwrap().waiting().chat_draft(),
        "pisze"
    );

    key(&mut app, KeyCode::PageDown);
    assert_eq!(shown(&app), Some(PanelFormKind::Chat));
    assert_eq!(
        app.detail().view("a").unwrap().waiting().chat_draft(),
        "pisze"
    );
}

#[test]
fn a_message_in_the_chat_is_sent_as_a_comment_after_the_confirmation() {
    let mut app = opened(asking());
    key(&mut app, KeyCode::PageDown);
    typed(&mut app, "sprawdź logi");
    assert_eq!(key(&mut app, KeyCode::Enter), Request::None);
    assert!(app.form_confirming(), "Enter asks before it sends");
    let Request::Answer(request) = key(&mut app, KeyCode::Enter) else {
        panic!("the confirmed message is sent");
    };
    assert_eq!(request.submit, Submit::Comment("sprawdź logi".to_string()));
}

fn shift_delete(app: &mut TaskApp) -> Request {
    app.on_key(KeyEvent::new(KeyCode::Delete, KeyModifiers::SHIFT))
}

#[test]
fn shift_delete_clears_the_agent_message_only_and_keeps_the_answer_draft() {
    let mut app = opened(asking());
    key(&mut app, KeyCode::Enter);
    typed(&mut app, "odpowiedź");
    key(&mut app, KeyCode::PageDown);
    assert!(screen(&mut app, 120, 40).contains("Shift+Delete"));
    typed(&mut app, "pierwsza\nlinia");
    shift_delete(&mut app);
    let waiting = app.detail().view("a").unwrap().waiting();
    assert_eq!(waiting.chat_draft(), "");
    assert!(waiting.is_typing(), "the box keeps the keys");
    assert_eq!(app.notifier().latest().unwrap().text, "draft cleared");
    assert!(
        app.detail().draft("a").unwrap().contains("odpowiedź"),
        "the draft of the other form stays"
    );
}

#[test]
fn shift_delete_on_the_box_of_leftovers_removes_the_answer_and_the_agent_message_drafts() {
    let mut app = opened(asking());
    key(&mut app, KeyCode::Enter);
    typed(&mut app, "odpowiedź");
    key(&mut app, KeyCode::PageDown);
    typed(&mut app, "wiadomość");
    // The waiting goes away and no form is on offer: both drafts are left.
    app.load(listing(
        vec![titled(with_panel(running()), "NAR-12")],
        "gone",
    ));
    assert!(shown(&app).is_none(), "no form is on offer");
    assert!(app.detail().has_drafts());

    // The focus is not taken from the details; Tab gives it to the box, and
    // both drafts are listed.
    assert!(!app.panel_focused());
    key(&mut app, KeyCode::Tab);
    assert!(app.panel_focused(), "Tab gives the keys to the box");
    let drawn = screen(&mut app, 120, 40);
    assert!(
        drawn.contains("odpowiedź") && drawn.contains("wiadomość"),
        "{drawn}"
    );

    shift_delete(&mut app);
    assert!(
        !app.detail().view("a").unwrap().waiting().is_present(),
        "{}",
        screen(&mut app, 120, 40)
    );
    assert!(!app.detail().has_drafts(), "both drafts are gone");
    assert_eq!(app.notifier().latest().unwrap().text, "draft cleared");
}

#[tokio::test]
async fn a_message_sent_after_shift_delete_is_a_new_message_under_a_new_key() {
    let mut app = opened(asking());
    key(&mut app, KeyCode::PageDown);
    typed(&mut app, "stary");
    key(&mut app, KeyCode::Enter);
    let Request::Answer(first) = key(&mut app, KeyCode::Enter) else {
        panic!("the confirmed message is sent");
    };
    // The server is not reachable: the failure is retryable and keeps the key.
    app.dispatch(Request::Answer(first.clone())).await;
    // The link is back: a send is allowed again.
    app.load(listing(vec![titled(asking(), "NAR-12")], "back"));

    assert!(app.detail().view("a").unwrap().waiting().error().is_some());

    shift_delete(&mut app);
    assert_eq!(app.detail().view("a").unwrap().waiting().error(), None);
    typed(&mut app, "nowy");
    assert_eq!(
        app.detail().view("a").unwrap().waiting().chat_draft(),
        "nowy"
    );
    key(&mut app, KeyCode::Enter);
    assert!(app.form_confirming(), "{}", screen(&mut app, 120, 40));
    let Request::Answer(second) = key(&mut app, KeyCode::Enter) else {
        panic!("the new message is sent");
    };
    assert_eq!(second.submit, Submit::Comment("nowy".to_string()));
    assert_ne!(second.key, first.key, "a cleared draft is not a retry");
}

#[test]
fn shift_delete_does_nothing_while_the_agent_message_is_confirmed() {
    let mut app = opened(asking());
    key(&mut app, KeyCode::PageDown);
    typed(&mut app, "sprawdź logi");
    key(&mut app, KeyCode::Enter);
    assert!(app.form_confirming());
    shift_delete(&mut app);
    assert!(app.form_confirming());
    key(&mut app, KeyCode::Esc);
    assert!(!app.form_confirming());
    assert_eq!(
        app.detail().view("a").unwrap().waiting().chat_draft(),
        "sprawdź logi"
    );
}

/// The timeline read that follows every change of the row's revision.
fn timeline_read(app: &mut TaskApp) {
    app.on_detail_read(
        "a",
        1,
        DetailRead::Timeline(Ok(timeline("a", vec![], None))),
    );
}

#[test]
fn the_confirmation_of_an_answer_survives_a_read_of_the_timeline() {
    let mut app = opened(asking());
    key(&mut app, KeyCode::Enter);
    typed(&mut app, "v2");
    assert_eq!(key(&mut app, KeyCode::Enter), Request::None);
    assert!(app.form_confirming(), "Enter asks before it sends");

    timeline_read(&mut app);

    assert!(app.form_confirming(), "the read closed the confirmation");
    let Request::Answer(request) = key(&mut app, KeyCode::Enter) else {
        panic!("the first Enter in the window sends the answer");
    };
    assert!(
        matches!(request.submit, Submit::Input { .. }),
        "{:?}",
        request.submit
    );
}

#[test]
fn the_same_listing_keeps_the_focus_and_the_confirmation() {
    let mut app = opened(asking());
    key(&mut app, KeyCode::Enter);
    typed(&mut app, "v2");
    key(&mut app, KeyCode::Enter);
    assert!(app.form_confirming());
    app.load(listing(vec![titled(asking(), "NAR-12")], "c"));
    assert!(app.form_confirming());
    assert!(app.detail().view("a").unwrap().waiting().is_confirming());
}

#[test]
fn a_refused_confirmation_says_why_in_the_panel_and_keeps_the_text() {
    let mut app = opened(asking());
    key(&mut app, KeyCode::Enter);
    typed(&mut app, "v2");
    key(&mut app, KeyCode::Enter);
    app.on_stream(Some(Err(ClientError::Unavailable("down".into()))));

    assert_eq!(key(&mut app, KeyCode::Enter), Request::None);

    let drawn = screen(&mut app, 120, 40);
    assert!(drawn.contains("✗") && drawn.contains("blocked"), "{drawn}");
    assert!(drawn.contains("v2"), "{drawn}");
}

#[test]
fn a_second_send_waits_for_the_first_to_settle() {
    let mut app = opened(asking());
    key(&mut app, KeyCode::Enter);
    typed(&mut app, "v2");
    key(&mut app, KeyCode::Enter);
    let Request::Answer(_) = key(&mut app, KeyCode::Enter) else {
        panic!("the confirmed answer is sent");
    };
    // The answer is not settled yet: nothing is sent twice.
    key(&mut app, KeyCode::Enter);
    let again = key(&mut app, KeyCode::Enter);
    assert_eq!(again, Request::None, "the second send must wait");
}

#[test]
fn a_new_default_takes_the_view_and_the_chat_draft_stays() {
    // The operator writes in the chat of a paused task; the agent then asks.
    let paused = with_panel(with_runner(
        with_controller(task("a", "stopped", 1)),
        ExecutionStatus::Running,
        "review_scope",
    ));
    let mut app = opened(paused);
    assert_eq!(shown(&app), Some(PanelFormKind::Chat));
    typed(&mut app, "szkic");

    app.load(listing(vec![titled(asking(), "NAR-12")], "d"));
    assert_eq!(shown(&app), Some(PanelFormKind::Answer));
    key(&mut app, KeyCode::PageDown);
    assert_eq!(shown(&app), Some(PanelFormKind::Chat));
    assert_eq!(
        app.detail().view("a").unwrap().waiting().chat_draft(),
        "szkic"
    );
}

#[test]
fn a_working_agent_has_no_panel() {
    let working = with_panel(with_runner(
        with_controller(task("a", "running", 1)),
        ExecutionStatus::Running,
        "review_scope",
    ));
    let mut app = app();
    app.load(listing(vec![titled(working, "NAR-12")], "c"));
    key(&mut app, KeyCode::Char(' '));
    key(&mut app, KeyCode::Enter);
    assert!(!app.panel_focused());
    assert!(!app
        .detail()
        .view("a")
        .is_some_and(|view| view.waiting().is_present()));
}

#[test]
fn with_one_form_the_page_keys_change_nothing_and_the_panel_stays() {
    let paused = with_panel(with_runner(
        with_controller(task("a", "stopped", 1)),
        ExecutionStatus::Running,
        "review_scope",
    ));
    let mut app = opened(paused);
    assert_eq!(app.detail().view("a").unwrap().waiting().form_count(), 1);
    key(&mut app, KeyCode::PageDown);
    key(&mut app, KeyCode::PageUp);
    assert_eq!(shown(&app), Some(PanelFormKind::Chat));
    assert!(app.panel_focused());
    assert!(!app.detail().view("a").unwrap().waiting().is_collapsed());
}

#[test]
fn tab_and_esc_fold_the_panel_and_tab_brings_back_the_form_with_its_draft() {
    for leave in [KeyCode::Tab, KeyCode::Esc] {
        let mut app = opened(asking());
        key(&mut app, KeyCode::PageDown);
        typed(&mut app, "szkic");
        key(&mut app, leave);
        assert!(!app.panel_focused(), "{leave:?} leaves the panel");
        let waiting = app.detail().view("a").unwrap().waiting();
        assert!(waiting.is_collapsed(), "{leave:?} folds the panel");
        assert_eq!(waiting.active_form(), Some(PanelFormKind::Chat));
        let folded = screen(&mut app, 120, 40);
        assert!(folded.contains("[TAB] answer"), "{folded}");
        assert!(!folded.contains("Chat with the agent"), "{folded}");

        key(&mut app, KeyCode::Tab);
        assert!(app.panel_focused());
        let waiting = app.detail().view("a").unwrap().waiting();
        assert!(!waiting.is_collapsed());
        assert_eq!(waiting.active_form(), Some(PanelFormKind::Chat));
        assert_eq!(waiting.chat_draft(), "szkic");
    }
}

#[test]
fn esc_in_a_confirmation_closes_only_the_confirmation() {
    let mut app = opened(asking());
    key(&mut app, KeyCode::Enter);
    typed(&mut app, "v2");
    key(&mut app, KeyCode::Enter);
    assert!(app.form_confirming());
    key(&mut app, KeyCode::Esc);
    assert!(!app.form_confirming());
    assert!(app.panel_focused());
    assert!(!app.detail().view("a").unwrap().waiting().is_collapsed());
}

#[test]
fn a_new_waiting_unfolds_the_folded_panel() {
    let paused = with_panel(with_runner(
        with_controller(task("a", "stopped", 1)),
        ExecutionStatus::Running,
        "review_scope",
    ));
    let mut app = opened(paused);
    key(&mut app, KeyCode::Tab);
    assert!(app.detail().view("a").unwrap().waiting().is_collapsed());

    app.load(listing(vec![titled(asking(), "NAR-12")], "d"));
    let waiting = app.detail().view("a").unwrap().waiting();
    assert!(!waiting.is_collapsed());
    assert_eq!(waiting.active_form(), Some(PanelFormKind::Answer));
}

#[test]
fn a_form_of_an_unknown_kind_sends_nothing_for_the_wait_behind_it() {
    let mut task = asking();
    let offer = task.panel.as_mut().expect("panel");
    offer.forms.insert(
        0,
        PanelForm {
            kind: PanelFormKind::Unrecognized,
            waiting_id: None,
            choices: Vec::new(),
            definition: None,
        },
    );
    offer.default = Some(0);
    let mut app = opened(task);
    assert_eq!(shown(&app), Some(PanelFormKind::Unrecognized));

    typed(&mut app, "x");
    assert_eq!(key(&mut app, KeyCode::Enter), Request::None);
    assert_eq!(key(&mut app, KeyCode::Enter), Request::None);

    // The wait is still there, behind the next form.
    key(&mut app, KeyCode::PageDown);
    assert_eq!(shown(&app), Some(PanelFormKind::Answer));
}

#[test]
fn a_form_of_an_unknown_kind_that_names_a_wait_does_not_take_the_wait_entry() {
    let mut task = asking();
    let offer = task.panel.as_mut().expect("panel");
    let waiting_id = offer.forms[0]
        .waiting_id
        .clone()
        .expect("the answer's wait");
    offer.forms.insert(
        0,
        PanelForm {
            kind: PanelFormKind::Unrecognized,
            waiting_id: Some(waiting_id),
            choices: Vec::new(),
            definition: None,
        },
    );
    offer.default = Some(0);
    let mut app = opened(task);
    assert_eq!(shown(&app), Some(PanelFormKind::Unrecognized));

    typed(&mut app, "x");
    assert_eq!(key(&mut app, KeyCode::Enter), Request::None);
    assert_eq!(key(&mut app, KeyCode::Enter), Request::None);

    // The answer form behind it still answers the wait.
    key(&mut app, KeyCode::PageDown);
    assert_eq!(shown(&app), Some(PanelFormKind::Answer));
}

#[test]
fn the_panel_shows_the_definition_of_the_server_and_not_a_copy_of_its_own() {
    let mut task = asking();
    let offer = task.panel.as_mut().expect("panel");
    let answer = offer
        .forms
        .iter_mut()
        .find(|form| form.kind == PanelFormKind::Answer)
        .expect("the answer form");
    let definition = answer.definition.as_mut().expect("the server's definition");
    definition.entries[0].label = "Etykieta z serwera".to_string();
    definition.entries[0].summary = "podsumowanie z serwera".to_string();
    definition
        .context
        .push(PanelContextLine::plain("kontekst z serwera"));

    let mut app = opened(task);
    let drawn = screen(&mut app, 120, 40);
    assert!(drawn.contains("kontekst z serwera"), "{drawn}");

    // The composer takes the answer once the operator enters its field.
    key(&mut app, KeyCode::Enter);
    typed(&mut app, "v2");
    let request = enter_until_sent(&mut app);
    assert_eq!(request.summary, "podsumowanie z serwera");
}

/// A task with a manual action form that offers `action` and nothing else.
fn action_task(action: TaskActionId, runner_state: &str) -> TaskSummary {
    let mut task = with_panel(with_runner(
        with_controller(task("a", runner_state, 1)),
        ExecutionStatus::Running,
        "review_scope",
    ));
    let offer = task.panel.as_mut().expect("panel");
    offer.forms.push(PanelForm {
        kind: PanelFormKind::Action,
        waiting_id: None,
        choices: vec![PanelChoice {
            label: "Akcja".to_string(),
            description: None,
            action: Some(action),
        }],
        definition: None,
    });
    offer.default = Some(1);
    task
}

#[test]
fn a_form_of_an_unknown_kind_next_to_the_manual_action_form_does_not_show_its_chooser() {
    let mut task = action_task(TaskActionId::Resume, "stopped");
    let offer = task.panel.as_mut().expect("panel");
    offer.forms.insert(
        0,
        PanelForm {
            kind: PanelFormKind::Unrecognized,
            waiting_id: None,
            choices: Vec::new(),
            definition: None,
        },
    );
    offer.default = Some(0);
    let mut app = opened(task);
    assert_eq!(shown(&app), Some(PanelFormKind::Unrecognized));

    assert_eq!(key(&mut app, KeyCode::Enter), Request::None);
    assert_eq!(key(&mut app, KeyCode::Enter), Request::None);

    // The manual form is still there, behind the unknown one and the chat.
    for _ in 0..2 {
        key(&mut app, KeyCode::PageDown);
    }
    assert_eq!(shown(&app), Some(PanelFormKind::Action));
}

#[test]
fn a_wait_the_server_gave_no_definition_for_shows_no_content() {
    // A server from before the panel field sends no forms, so nothing says
    // what the wait asks: the panel does not guess.
    let mut old = with_pending(running(), question());
    old.panel = None;
    let mut app = opened(old);
    assert_eq!(shown(&app), None);
    let drawn = screen(&mut app, 120, 40);
    assert!(
        drawn.contains("The text of the wait has not arrived yet"),
        "{drawn}"
    );
}

#[test]
fn the_chat_box_grows_with_the_text_up_to_half_the_details() {
    let paused = with_panel(with_runner(
        with_controller(task("a", "stopped", 1)),
        ExecutionStatus::Running,
        "review_scope",
    ));
    let mut app = opened(paused);
    let one_line = screen(&mut app, 120, 40);
    typed(&mut app, "a");
    for _ in 0..3 {
        app.on_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL));
        typed(&mut app, "b");
    }
    let grown = screen(&mut app, 120, 40);
    let height = |screen: &str| {
        screen
            .lines()
            .position(|row| row.contains("Chat with the agent"))
            .map(|top| screen.lines().count() - top)
            .expect("the chat heading")
    };
    assert!(height(&grown) > height(&one_line), "{one_line}\n{grown}");
    for _ in 0..30 {
        app.on_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL));
        typed(&mut app, "c");
    }
    let limited = screen(&mut app, 120, 40);
    assert!(
        height(&limited) <= 40 / 2 + 8,
        "the box stops at half the details:\n{limited}"
    );
}

/// Presses `Enter` until a form hands over its request: a choice, then the
/// confirmation of it.
fn enter_until_sent(app: &mut TaskApp) -> narsor::tui::task_app::panel::AnswerRequest {
    for _ in 0..4 {
        if let Request::Answer(request) = key(app, KeyCode::Enter) {
            return *request;
        }
    }
    panic!("the form sent nothing: {}", screen(app, 120, 40));
}

fn entry_limit_wait() -> TaskSummary {
    let mut form = question();
    form["continuation"] = json!("entry_limit");
    form["fields"] = json!([{
        "name": "entry_limit_decision",
        "type": "select",
        "options": ["continue", "reset_counter"],
        "required": false
    }]);
    form["outputs"] = json!([{ "label": "clean" }, { "label": "findings" }]);
    form["entry_limit"] = json!({ "entries": 5, "max_entries": 5 });
    with_panel(with_pending(running(), form))
}

#[test]
fn the_permission_form_sends_the_decision_on_its_wait() {
    let mut app = opened(permission_wait());
    assert_eq!(shown(&app), Some(PanelFormKind::Permission));
    let request = enter_until_sent(&mut app);
    assert_eq!(request.waiting_id, "ep-q");
    let Submit::Input {
        pending_input_id,
        delivery,
    } = request.submit
    else {
        panic!("the permission answers the pending input");
    };
    assert_eq!(pending_input_id, "ep-q");
    let decision = delivery.permission_decision.expect("a decision");
    assert_eq!(decision.denial_index, None, "{decision:?}");
    assert_eq!(decision.decision, PermissionDecisionKindDto::Deny);
    assert_eq!(decision.scope, None);
    assert_eq!(decision.message, None);
}

#[test]
fn the_entry_limit_form_sends_the_reset_decision_on_its_wait() {
    let mut app = opened(entry_limit_wait());
    key(&mut app, KeyCode::Down);
    let request = enter_until_sent(&mut app);
    assert_eq!(request.waiting_id, "ep-q");
    assert_eq!(request.summary, "counter reset and continued");
    let Submit::Input { delivery, .. } = request.submit else {
        panic!("the entry limit answers the pending input");
    };
    assert_eq!(
        delivery.values.get(ENTRY_LIMIT_DECISION_FIELD),
        Some(&json!(ENTRY_LIMIT_RESET_COUNTER)),
        "{delivery:?}"
    );
}

#[test]
fn the_entry_limit_form_sends_the_decision_on_its_wait() {
    let mut app = opened(entry_limit_wait());
    assert_eq!(shown(&app), Some(PanelFormKind::EntryLimit));
    let request = enter_until_sent(&mut app);
    assert_eq!(request.waiting_id, "ep-q");
    let Submit::Input {
        pending_input_id,
        delivery,
    } = request.submit
    else {
        panic!("the entry limit answers the pending input");
    };
    assert_eq!(pending_input_id, "ep-q");
    assert_eq!(
        delivery.values.get(ENTRY_LIMIT_DECISION_FIELD),
        Some(&json!(ENTRY_LIMIT_CONTINUE)),
        "{delivery:?}"
    );
}

// -- `prepare`: the refusals ------------------------------------------------

/// A panel that has taken `task`, as the application would.
fn synced(task: &TaskSummary) -> WaitingPanel {
    let mut panel = WaitingPanel::default();
    panel.sync(task, &[]);
    panel
}

fn choice(index: usize) -> Submission {
    Submission {
        index,
        label: String::new(),
        values: Vec::new(),
    }
}

#[test]
fn nothing_is_sent_from_a_form_that_has_no_entry() {
    let task = asking();
    let mut panel = synced(&task);
    panel.on_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE));
    assert_eq!(panel.active_form(), Some(PanelFormKind::Chat));
    assert_eq!(
        panel.prepare(&task, &choice(0)).unwrap_err(),
        "There is nothing to send."
    );
}

#[test]
fn an_action_the_owner_panel_does_not_have_is_refused() {
    let task = waiting_on(
        task("a", "interrupted", 1),
        AttentionKind::ProvisioningFailed,
        "provisioning-1",
        None,
    );
    let mut panel = synced(&task);
    assert_eq!(
        panel.prepare(&task, &choice(99)).unwrap_err(),
        "This action does not exist."
    );
    let request = panel.prepare(&task, &choice(0)).expect("the first action");
    assert_eq!(request.submit, Submit::Owner(OwnerCommand::Start));
}

#[test]
fn an_action_the_operator_panel_does_not_have_is_refused() {
    let task = waiting_on(
        with_runner(
            with_controller(task("a", "stopped", 1)),
            ExecutionStatus::Running,
            "test",
        ),
        AttentionKind::FailedStep,
        "fk1",
        Some("test"),
    );
    let mut panel = synced(&task);
    assert_eq!(
        panel.prepare(&task, &choice(99)).unwrap_err(),
        "This action does not exist."
    );
}

#[test]
fn a_wait_of_a_kind_the_client_does_not_know_has_no_content_to_send() {
    let task = waiting_on(
        with_runner(
            with_controller(task("a", "stopped", 1)),
            ExecutionStatus::Running,
            "test",
        ),
        AttentionKind::Unrecognized,
        "w1",
        Some("test"),
    );
    let mut panel = synced(&task);
    assert_eq!(
        panel.prepare(&task, &choice(0)).unwrap_err(),
        "The text of the wait has not arrived yet."
    );
}

#[test]
fn an_empty_message_is_not_sent() {
    let task = asking();
    let mut panel = synced(&task);
    assert_eq!(
        panel.prepare_comment(&task, String::new()).unwrap_err(),
        "Write what the agent should see."
    );
}

// -- the send lock, the notice of a changed form, the window of a rebuild ----

/// A task whose runner failed to provision: the server's offer, with
/// `Start again` first, `Clone`, and the irreversible `Archive` last.
fn provisioning_failed() -> TaskSummary {
    waiting_on(
        task("a", "interrupted", 1),
        AttentionKind::ProvisioningFailed,
        "provisioning-1",
        None,
    )
}

/// #308: the panel of a failed provisioning and the `.` menu show the same
/// actions, labels and descriptions: the server's offer, and nothing of the
/// client's own (no message to the agent, no refresh of the environment).
#[test]
fn a_failed_provisioning_shows_the_servers_offer_in_the_panel_and_the_menu_alike() {
    let task = provisioning_failed();
    let served: Vec<_> = task
        .actions
        .iter()
        .flatten()
        .map(|offer| (offer.id, offer.label.clone(), offer.description.clone()))
        .collect();
    let ids: Vec<_> = served.iter().map(|(id, _, _)| *id).collect();
    assert_eq!(
        ids,
        [
            TaskActionId::Restart,
            TaskActionId::Clone,
            TaskActionId::Archive
        ]
    );
    let served: Vec<_> = served
        .into_iter()
        .map(|(_, label, description)| (label.unwrap(), description.unwrap()))
        .collect();
    let drawn = |items: &[narsor::tui::chooser::ChooserItem]| -> Vec<(String, String)> {
        items
            .iter()
            .map(|item| (item.label.clone(), item.description.clone()))
            .collect()
    };

    let app = opened(task.clone());
    let panel = drawn(
        app.detail()
            .view("a")
            .unwrap()
            .waiting()
            .chooser()
            .expect("the panel of the wait")
            .items(),
    );

    let mut menu = self::app();
    menu.load(listing(vec![titled(task, "NAR-12")], "c"));
    key(&mut menu, KeyCode::Char('.'));
    let menu = drawn(
        menu.overlay()
            .and_then(Overlay::actions)
            .expect("the `.` menu")
            .form()
            .chooser()
            .items(),
    );

    assert_eq!(panel, served);
    assert_eq!(menu, served);

    // Clone from the panel opens the new-task form, as from the menu.
    let mut app = app;
    key(&mut app, KeyCode::Down);
    let opened_clone =
        (0..4).any(|_| matches!(key(&mut app, KeyCode::Enter), Request::OpenClone(_)));
    assert!(opened_clone, "Clone opens the new-task form");
}

#[test]
fn a_second_prepare_of_the_same_decision_waits_for_the_first() {
    let task = provisioning_failed();
    let mut panel = synced(&task);
    panel.prepare(&task, &choice(0)).expect("the first send");
    assert_eq!(
        panel.prepare(&task, &choice(0)).unwrap_err(),
        "A save is in progress."
    );
}

#[test]
fn a_second_comment_of_the_same_text_waits_for_the_first() {
    let task = provisioning_failed();
    let mut panel = synced(&task);
    panel
        .prepare_comment(&task, "uwaga".to_string())
        .expect("the first send");
    assert_eq!(
        panel
            .prepare_comment(&task, "uwaga".to_string())
            .unwrap_err(),
        "A save is in progress."
    );
}

/// A control plane that takes every input as queued, lists `tasks` and refuses
/// every other request with "not found".

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_connection_frees_the_decision_for_a_retry() {
    // Nothing listens on the port of `app()`: the send is lost in transit.
    let mut app = opened(provisioning_failed());
    let first = enter_until_sent(&mut app);
    app.perform(Request::Answer(Box::new(first.clone()))).await;

    // The connection is back with the next read of the list.
    app.load(listing(vec![titled(provisioning_failed(), "NAR-12")], "d"));
    let retry = enter_until_sent(&mut app);
    assert_eq!(first.submit, retry.submit);
}

#[test]
fn the_panel_says_the_save_is_running_while_the_first_send_is_not_settled() {
    let mut app = opened(provisioning_failed());
    enter_until_sent(&mut app);

    // The send is not settled yet: the same decision is not sent twice.
    for _ in 0..2 {
        assert_eq!(key(&mut app, KeyCode::Enter), Request::None);
    }
    let drawn = screen(&mut app, 120, 40);
    assert!(drawn.contains("A save is in progress"), "{drawn}");
}

#[test]
fn an_irreversible_action_that_the_operator_declines_can_be_prepared_again() {
    let mut app = opened(provisioning_failed());
    // Start again, Clone, then the irreversible Archive.
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Down);
    assert_eq!(key(&mut app, KeyCode::Enter), Request::None);
    assert!(
        app.overlay().and_then(Overlay::confirmation).is_some(),
        "the irreversible action asks first"
    );

    key(&mut app, KeyCode::Char('n'));
    assert!(app.overlay().and_then(Overlay::confirmation).is_none());

    // The decision was never sent: choosing it again asks again.
    assert_eq!(key(&mut app, KeyCode::Enter), Request::None);
    assert!(
        app.overlay().and_then(Overlay::confirmation).is_some(),
        "the window opens again"
    );
    let drawn = screen(&mut app, 120, 40);
    assert!(!drawn.contains("A save is in progress"), "{drawn}");
}

/// What the bar of notices says last.
fn note(app: &TaskApp) -> String {
    app.notifier()
        .latest()
        .map(|note| note.text.clone())
        .unwrap_or_default()
}

#[test]
fn a_new_default_form_warns_the_operator_who_was_typing() {
    let mut app = opened(asking());
    key(&mut app, KeyCode::Enter);
    typed(&mut app, "v2");
    assert!(app.detail().view("a").unwrap().waiting().is_typing());

    app.load(listing(vec![titled(permission_wait(), "NAR-12")], "d"));

    assert_eq!(shown(&app), Some(PanelFormKind::Permission));
    assert!(note(&app).contains("the form changed"), "{}", note(&app));
    assert_eq!(app.notifier().latest().unwrap().severity, Severity::Warning);
}

#[test]
fn a_new_default_form_warns_the_operator_who_was_confirming() {
    let mut app = opened(asking());
    key(&mut app, KeyCode::Enter);
    typed(&mut app, "v2");
    key(&mut app, KeyCode::Enter);
    assert!(app.form_confirming());

    app.load(listing(vec![titled(permission_wait(), "NAR-12")], "d"));

    assert!(note(&app).contains("the form changed"), "{}", note(&app));
}

/// [`permission_wait`] under another waiting identity.
fn other_permission_wait() -> TaskSummary {
    let mut form = question();
    form["episode"] = json!("ep-p2");
    form["continuation"] = json!("resolve_permission");
    form["permission"] = json!({ "denials": [{
        "tool_name": "Bash",
        "tool_use_id": "t1",
        "input": { "command": "cargo test" },
        "cwd": "/tmp/task",
        "reason_type": "asyncAgent",
        "reason": "This command requires approval."
    }] });
    form["agent_harness"] = json!("claude-code");
    form["agent_session_id"] = json!("s1");
    with_panel(with_pending(running(), form))
}

/// The panel checks who was writing in the form that is replaced, not in the
/// one that comes: the new form has another waiting identity.
#[test]
fn the_switch_is_judged_by_the_form_that_was_replaced() {
    let mut panel = synced(&asking());
    for code in [KeyCode::Enter, KeyCode::Char('v'), KeyCode::Char('2')] {
        panel.on_key(KeyEvent::new(code, KeyModifiers::NONE));
    }
    assert!(panel.is_typing());

    let effect = panel.sync(&other_permission_wait(), &[]);

    assert_eq!(panel.active_form(), Some(PanelFormKind::Permission));
    assert!(effect.switched);
}

#[test]
fn the_switch_is_not_reported_when_nobody_was_writing() {
    let mut panel = synced(&asking());

    let effect = panel.sync(&other_permission_wait(), &[]);

    assert_eq!(panel.active_form(), Some(PanelFormKind::Permission));
    assert!(!effect.switched);
}

#[test]
fn a_new_default_form_does_not_warn_the_operator_who_was_not_writing() {
    let mut app = opened(asking());

    app.load(listing(vec![titled(permission_wait(), "NAR-12")], "d"));

    assert_eq!(shown(&app), Some(PanelFormKind::Permission));
    assert!(!note(&app).contains("the form changed"), "{}", note(&app));
}

#[test]
fn the_draft_of_a_form_stays_when_page_down_switches_to_the_chat() {
    let mut app = opened(asking());
    key(&mut app, KeyCode::Enter);
    typed(&mut app, "v2");

    key(&mut app, KeyCode::PageDown);
    assert_eq!(shown(&app), Some(PanelFormKind::Chat));
    assert!(!note(&app).contains("the form changed"), "{}", note(&app));
    assert!(
        app.detail()
            .draft("a")
            .is_some_and(|draft| draft.contains("v2")),
        "{:?}",
        app.detail().draft("a")
    );

    key(&mut app, KeyCode::PageDown);
    assert_eq!(shown(&app), Some(PanelFormKind::Answer));
    assert!(
        app.detail()
            .draft("a")
            .is_some_and(|draft| draft.contains("v2")),
        "{:?}",
        app.detail().draft("a")
    );
}

/// A task that waits on the conductor's proposal `p1`.
fn proposal_wait() -> TaskSummary {
    waiting_on(running(), AttentionKind::ConductorProposal, "p1", None)
}

/// A conductor that holds the proposal `p1`.
fn conductor_with_proposal() -> narsor_protocol::controller::ConductorView {
    task_app_support::conductor_view(
        Vec::new(),
        json!({
            "proposals": [{
                "proposal_id": "p1",
                "text": "Uruchom krok od nowa",
                "at": "2026-10-09T12:00:00Z",
                "record": {
                    "episode": "fk1",
                    "state_id": "test",
                    "proposal": {
                        "kind": "retry",
                        "summary": "Uruchom krok od nowa",
                        "text": "z nowszym toolchainem"
                    },
                    "confidence": "high",
                    "rationale": "Błąd wygląda na przejściowy."
                },
                "state": "pending"
            }]
        }),
    )
}

#[test]
fn a_read_that_changes_the_chosen_entry_closes_the_window_and_the_panel_says_so() {
    let mut app = opened(proposal_wait());
    // The first entry after action 0, while the proposal is still being read.
    key(&mut app, KeyCode::Char('2'));
    assert_eq!(key(&mut app, KeyCode::Enter), Request::None);
    assert!(app.form_confirming(), "Enter asks before it sends");

    // The proposal comes in and the entry says something else.
    app.on_detail_read(
        "a",
        1,
        DetailRead::Conductor(Ok(
            narsor::controller_protocol::ConductorReadResponse::Available {
                conductor: Box::new(conductor_with_proposal()),
                source: narsor_engine::controller_protocol::ExecutionEventsSource::Runner,
            },
        )),
    );

    assert!(!app.form_confirming(), "the window of another entry closed");
    let drawn = screen(&mut app, 120, 40);
    assert!(drawn.contains("The list of options"), "{drawn}");
}

#[test]
fn page_keys_scroll_an_unfolded_question_in_a_panel_without_server_forms() {
    let mut form = question();
    form["continuation"] = json!("resolve_output");
    form["outputs"] = json!([{ "label": "go" }, { "label": "stop" }]);
    let mut task = with_pending(running(), form);
    task.panel = None;
    let lines: Vec<String> = (1..=12).map(|n| format!("linia {n} pytania")).collect();
    task.runner.as_mut().expect("a runner").problem =
        Some(narsor_engine::controller_protocol::RunnerProblem {
            code: "ep-q".to_string(),
            message: lines.join("\n"),
        });
    let mut app = opened(task);
    let _ = screen(&mut app, 60, 24);
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Up);
    key(&mut app, KeyCode::Up);
    key(&mut app, KeyCode::Enter);
    let before = screen(&mut app, 60, 24);
    assert!(before.contains("linia 1 pytania"), "{before}");

    key(&mut app, KeyCode::PageDown);

    let paged = screen(&mut app, 60, 24);
    assert!(!paged.contains("linia 1 pytania"), "{paged}");
}

#[test]
fn once_the_connection_is_back_the_first_enter_in_the_window_sends() {
    let mut app = opened(asking());
    key(&mut app, KeyCode::Enter);
    typed(&mut app, "v2");
    key(&mut app, KeyCode::Enter);
    app.on_stream(Some(Err(ClientError::Unavailable("down".into()))));
    assert!(app.form_confirming(), "the drop alone keeps the window");

    app.load(listing(vec![titled(asking(), "NAR-12")], "d"));
    assert!(app.form_confirming(), "the read keeps the window");

    let Request::Answer(request) = key(&mut app, KeyCode::Enter) else {
        panic!("the first Enter after the connection came back sends");
    };
    assert!(
        matches!(request.submit, Submit::Input { .. }),
        "{:?}",
        request.submit
    );
}

#[test]
fn an_empty_required_field_shows_its_error_at_the_field() {
    let mut app = opened(asking());
    key(&mut app, KeyCode::Enter);

    // Nothing is typed: the form does not send and says why at the field.
    for _ in 0..2 {
        assert_eq!(key(&mut app, KeyCode::Enter), Request::None);
    }
    assert!(!app.form_confirming());
    let drawn = screen(&mut app, 120, 40);
    assert!(drawn.contains("✗"), "{drawn}");
}

/// An agent's question with a menu of three options, as the engine asks it:
/// the option, a note that goes with it, and a free answer.
fn menu_question(instruction: &str) -> TaskSummary {
    let mut form = question();
    form["instruction"] = json!(instruction);
    form["fields"] = json!([
        { "name": "option", "type": "select", "options": ["v1", "v2", "v3"] },
        { "name": "comment", "type": "text" },
        { "name": "answer", "type": "text" }
    ]);
    with_panel(with_pending(running(), form))
}

/// The option and the note an answer delivers.
fn option_and_note(
    request: narsor::tui::task_app::panel::AnswerRequest,
) -> (String, Option<String>) {
    let Submit::Input { delivery, .. } = request.submit else {
        panic!("the option answers the pending input");
    };
    let text = |name: &str| {
        delivery
            .values
            .get(name)
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    (text("option").expect("an option"), text("comment"))
}

#[test]
fn the_note_goes_with_the_option_highlighted_at_send_time() {
    let mut app = opened(menu_question("Która wersja API?"));
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Enter);
    typed(&mut app, "na produkcji");
    assert_eq!(
        option_and_note(enter_until_sent(&mut app)),
        ("v2".to_string(), Some("na produkcji".to_string()))
    );

    // The note stays when the highlight moves, and goes with the new option.
    let mut app = opened(menu_question("Która wersja API?"));
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Enter);
    typed(&mut app, "uwaga");
    key(&mut app, KeyCode::Up);
    key(&mut app, KeyCode::Up);
    key(&mut app, KeyCode::Down);
    let drawn = screen(&mut app, 120, 40);
    assert_eq!(
        drawn.matches("uwaga").count(),
        1,
        "one note field:\n{drawn}"
    );
    key(&mut app, KeyCode::Enter);
    assert_eq!(
        option_and_note(enter_until_sent(&mut app)),
        ("v3".to_string(), Some("uwaga".to_string()))
    );
}

#[test]
fn an_option_is_sent_without_a_note() {
    let mut app = opened(menu_question("Która wersja API?"));
    assert_eq!(
        option_and_note(enter_until_sent(&mut app)),
        ("v1".to_string(), None)
    );
}

/// A question of `lines` lines, `linia 1 pytania` to `linia N pytania`.
fn long_question(lines: usize) -> String {
    (1..=lines)
        .map(|n| format!("linia {n} pytania"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn a_short_question_shows_whole_and_is_not_a_stop() {
    let mut app = opened(menu_question("pierwsza linia\ndruga linia\ntrzecia linia"));
    let before = screen(&mut app, 120, 40);
    for line in ["pierwsza linia", "druga linia", "trzecia linia"] {
        assert!(before.contains(line), "{before}");
    }
    key(&mut app, KeyCode::Home);
    key(&mut app, KeyCode::End);
    key(&mut app, KeyCode::Up);
    assert_eq!(
        screen(&mut app, 120, 40),
        before,
        "g, G and ↑ change nothing"
    );
}

#[test]
fn a_long_question_folds_to_five_lines_and_the_arrows_reach_it() {
    let mut app = opened(menu_question(&long_question(12)));
    let folded = screen(&mut app, 120, 60);
    assert!(folded.contains("linia 5 pytania"), "{folded}");
    assert!(!folded.contains("linia 6 pytania"), "{folded}");
    assert!(folded.contains("7 more lines"), "{folded}");

    key(&mut app, KeyCode::Up);
    let on_question = screen(&mut app, 120, 60);
    assert!(on_question.contains("> linia 1 pytania"), "{on_question}");

    // No option is highlighted: typed text has nowhere to go.
    key(&mut app, KeyCode::Char('x'));
    assert!(note(&app).contains("chat"), "{}", note(&app));

    key(&mut app, KeyCode::Enter);
    let expanded = screen(&mut app, 120, 60);
    assert!(expanded.contains("linia 12 pytania"), "{expanded}");

    key(&mut app, KeyCode::Enter);
    let folded_again = screen(&mut app, 120, 60);
    assert!(!folded_again.contains("linia 6 pytania"), "{folded_again}");

    // ↓ leaves the question for the first option, which sends.
    key(&mut app, KeyCode::Down);
    assert_eq!(
        option_and_note(enter_until_sent(&mut app)),
        ("v1".to_string(), None)
    );
}

#[test]
fn an_expanded_question_in_a_small_terminal_walks_its_rows_with_the_cursor() {
    let mut app = opened(with_long_question(menu_question("Która wersja API?"), 20));
    key(&mut app, KeyCode::Up);
    key(&mut app, KeyCode::Enter);
    let top = screen(&mut app, 60, 24);
    assert!(top.contains("> linia 1 pytania"), "{top}");
    assert!(!top.contains("linia 20 pytania"), "{top}");
    let mut bottom = top;
    for _ in 0..24 {
        key(&mut app, KeyCode::Down);
        bottom = screen(&mut app, 60, 24);
        if bottom.contains("linia 20 pytania") {
            break;
        }
    }
    assert!(bottom.contains("linia 20 pytania"), "{bottom}");
    assert!(
        bottom.contains("> linia"),
        "the cursor is still on the question:\n{bottom}"
    );
}

// -- the exit choice of the `.` menu opens the answer panel ----------------

const EXITS: [(&str, &str, Option<&str>); 2] = [
    ("done", "review", Some("Praca skończona.")),
    ("abandon", "cancelled", None),
];

/// An agent at work in a step with the exits of `EXITS`: the server offers
/// the exit choice in its menu and no form in its panel.
fn working_with_exits() -> TaskSummary {
    with_panel(task_app_support::with_transitions(
        with_runner(
            with_controller(task("a", "running", 1)),
            ExecutionStatus::Running,
            "review_scope",
        ),
        "review",
        &EXITS,
        Some(&["plan"]),
    ))
}

/// The same task after its step ended: stopped, so the server's panel has the
/// exits as its *Action* form.
fn stopped_with_exits() -> TaskSummary {
    with_panel(task_app_support::with_transitions(
        with_runner(
            with_controller(task("a", "stopped", 1)),
            ExecutionStatus::Running,
            "review_scope",
        ),
        "review",
        &EXITS,
        None,
    ))
}

fn loaded(task: TaskSummary) -> TaskApp {
    let mut app = app();
    app.load(listing(vec![titled(task, "NAR-12")], "c"));
    app
}

/// `.`, then the entry *Choose exit* of the menu.
fn choose_exit_choice(app: &mut TaskApp) {
    key(app, KeyCode::Char('.'));
    let labels = app
        .overlay()
        .and_then(Overlay::actions)
        .expect("the action menu")
        .labels();
    let index = labels
        .iter()
        .position(|label| label == "Choose exit")
        .unwrap_or_else(|| panic!("no exit choice in {labels:?}"));
    key(app, KeyCode::Char(char::from(b'1' + index as u8)));
    assert_eq!(key(app, KeyCode::Enter), Request::None);
}

fn confirming(app: &TaskApp) -> bool {
    app.detail().view("a").unwrap().waiting().is_confirming()
}

fn act_until_sent(app: &mut TaskApp) -> narsor::tui::task_app::actions::ActionRequest {
    for _ in 0..3 {
        if let Request::Act(request) = key(app, KeyCode::Enter) {
            return *request;
        }
    }
    panic!("nothing was sent: {}", screen(app, 120, 40));
}

#[test]
fn the_menu_entry_opens_the_exits_of_a_working_agent_in_the_answer_panel() {
    let mut app = loaded(working_with_exits());
    assert_eq!(shown(&app), None, "no form while the agent works");

    choose_exit_choice(&mut app);

    assert!(app.overlay().is_none(), "no submenu of exits");
    assert!(app.panel_focused());
    assert_eq!(shown(&app), Some(PanelFormKind::Action));
    let drawn = screen(&mut app, 120, 40);
    for expected in ["done → review", "abandon → cancelled", "Praca skończona."] {
        assert!(drawn.contains(expected), "{expected}:\n{drawn}");
    }
    assert!(!drawn.contains("Override"), "{drawn}");

    let request = act_until_sent(&mut app);
    assert_eq!(
        request.send,
        ActionSend::Operator(narsor_protocol::controller::OperatorCommand::Transition {
            target: "review".to_string(),
            forced: false,
            reason: None,
        })
    );
    assert!(!app.panel_focused(), "an exit ends the step");
    assert_eq!(shown(&app), None, "the form asked for goes with the send");
}

#[test]
fn the_form_asked_for_while_the_agent_works_goes_when_the_operator_leaves_the_panel() {
    let mut app = loaded(working_with_exits());
    choose_exit_choice(&mut app);
    assert_eq!(shown(&app), Some(PanelFormKind::Action));

    key(&mut app, KeyCode::Tab);

    assert_eq!(shown(&app), None);
    assert!(!app.detail().view("a").unwrap().waiting().is_present());
    // A new read of the task does not bring it back.
    app.load(listing(vec![titled(working_with_exits(), "NAR-12")], "d"));
    assert_eq!(shown(&app), None);
}

#[test]
fn the_form_asked_for_goes_with_a_note_when_the_exits_leave_the_offer() {
    let mut app = loaded(working_with_exits());
    choose_exit_choice(&mut app);

    let finished = with_panel(with_runner(
        with_controller(task("a", "running", 1)),
        ExecutionStatus::Running,
        "review_scope",
    ));
    app.load(listing(vec![titled(finished, "NAR-12")], "d"));

    assert_eq!(shown(&app), None);
    assert!(!app.panel_focused());
    assert!(
        note(&app).contains("is no longer available"),
        "{}",
        note(&app)
    );
}

#[test]
fn a_stopped_task_lists_its_exits_and_asks_before_sending_one() {
    let mut app = opened(stopped_with_exits());
    for _ in 0..3 {
        if shown(&app) == Some(PanelFormKind::Action) {
            break;
        }
        key(&mut app, KeyCode::PageDown);
    }
    assert_eq!(shown(&app), Some(PanelFormKind::Action));
    let drawn = screen(&mut app, 120, 40);
    assert!(drawn.contains("done → review"), "{drawn}");

    // A declined confirmation sends nothing and keeps the panel.
    assert_eq!(key(&mut app, KeyCode::Enter), Request::None);
    assert!(confirming(&app));
    assert_eq!(key(&mut app, KeyCode::Esc), Request::None);
    assert!(!confirming(&app));
    assert!(app.panel_focused());

    let request = act_until_sent(&mut app);
    assert_eq!(
        request.send,
        ActionSend::Operator(narsor_protocol::controller::OperatorCommand::Transition {
            target: "review".to_string(),
            forced: false,
            reason: None,
        })
    );
}

#[test]
fn an_exit_the_offer_no_longer_has_is_not_sent() {
    let mut app = opened(stopped_with_exits());
    for _ in 0..3 {
        if shown(&app) == Some(PanelFormKind::Action) {
            break;
        }
        key(&mut app, KeyCode::PageDown);
    }
    assert_eq!(key(&mut app, KeyCode::Enter), Request::None);
    assert!(confirming(&app));

    // The panel still lists the exit, but the offer of the menu lost it.
    let changed = stopped_with_exits();
    let mut changed = titled(changed, "NAR-12");
    changed.actions = Some(Vec::new());
    changed.revision += 1;
    app.load(listing(vec![changed], "d"));
    assert!(confirming(&app), "the same exit stays asked about");

    assert_eq!(key(&mut app, KeyCode::Enter), Request::None);
    assert!(note(&app).contains("unavailable"), "{}", note(&app));
}

#[test]
fn the_menu_entry_opens_the_wait_for_an_output_on_its_action_form() {
    let mut form = question();
    form["continuation"] = json!("resolve_output");
    form["outputs"] = json!([{ "label": "go" }, { "label": "stop" }]);
    let mut task = with_panel(task_app_support::with_transitions(
        with_pending(running(), form),
        "review_scope",
        &[("go", "next", None), ("stop", "cancelled", None)],
        Some(&["plan"]),
    ));
    for form in task.panel.as_mut().expect("a panel").forms.iter_mut() {
        if let Some(definition) = form.definition.as_mut() {
            definition.entries = ["go", "stop"]
                .map(|label| PanelEntry {
                    label: label.to_string(),
                    description: String::new(),
                    fields: Vec::new(),
                    resumes: None,
                    resumes_attempt: None,
                    recommended: false,
                    plan: PanelPlan::Answer,
                    summary: String::new(),
                })
                .to_vec();
        }
    }
    let mut app = loaded(task);
    choose_exit_choice(&mut app);
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Tab);

    choose_exit_choice(&mut app);

    assert!(app.panel_focused());
    assert_eq!(shown(&app), Some(PanelFormKind::Action));
    let drawn = screen(&mut app, 120, 40);
    assert!(drawn.contains("Która wersja API?"), "{drawn}");
    assert!(!drawn.contains("Override"), "{drawn}");
    let waiting = app.detail().view("a").expect("the view").waiting();
    assert_eq!(
        waiting.chooser().map(|chooser| chooser.selected()),
        Some(0),
        "the cursor is on the first output"
    );
}

#[test]
fn a_server_text_with_control_codes_in_an_exit_is_made_safe() {
    let task = with_panel(task_app_support::with_transitions(
        with_runner(
            with_controller(task("a", "running", 1)),
            ExecutionStatus::Running,
            "review_scope",
        ),
        "review",
        &[("ok", "ship", Some("Dobrze\u{1b}[31m czerwone"))],
        None,
    ));
    let mut app = loaded(task);
    choose_exit_choice(&mut app);
    let drawn = screen(&mut app, 120, 40);
    assert!(
        drawn.contains("Dobrze") && !drawn.contains('\u{1b}'),
        "{drawn}"
    );
}

// -- the question of every form ---------------------------------------------

/// `task` with a question of `lines` lines in the definition of each of its
/// forms, `linia 1 pytania` to `linia N pytania`.
fn with_long_question(mut task: TaskSummary, lines: usize) -> TaskSummary {
    for form in task.panel.as_mut().expect("a panel").forms.iter_mut() {
        if let Some(definition) = form.definition.as_mut() {
            definition.context = (1..=lines)
                .map(|n| PanelContextLine::plain(format!("linia {n} pytania")))
                .collect();
        }
    }
    task
}

#[test]
fn a_long_question_of_an_output_wait_folds_walks_unfolds_and_scrolls() {
    let mut app = opened(with_long_question(output_wait(), 12));
    let folded = screen(&mut app, 80, 30);
    assert!(folded.contains("linia 5 pytania"), "{folded}");
    assert!(!folded.contains("linia 6 pytania"), "{folded}");
    assert!(folded.contains("7 more lines"), "{folded}");

    key(&mut app, KeyCode::Up);
    assert!(screen(&mut app, 80, 30).contains("> linia 1 pytania"));
    key(&mut app, KeyCode::Enter);
    let unfolded = screen(&mut app, 80, 30);
    assert!(unfolded.contains("linia 12 pytania"), "{unfolded}");

    // In a small terminal the unfolded question scrolls by rows and pages.
    let mut small = opened(with_long_question(output_wait(), 12));
    key(&mut small, KeyCode::Up);
    key(&mut small, KeyCode::Enter);
    assert!(screen(&mut small, 60, 24).contains("> linia 1 pytania"));
    key(&mut small, KeyCode::PageDown);
    let paged = screen(&mut small, 60, 24);
    assert!(!paged.contains("linia 1 pytania"), "{paged}");
    key(&mut small, KeyCode::PageUp);
    assert!(screen(&mut small, 60, 24).contains("linia 1 pytania"));
    for _ in 0..30 {
        key(&mut small, KeyCode::Down);
    }
    assert!(
        !screen(&mut small, 60, 24).contains("> linia"),
        "after its last row ↓ leaves the question for the first choice"
    );
    assert_eq!(shown(&small), Some(PanelFormKind::Action));
}

#[test]
fn a_short_context_of_a_permission_is_not_a_stop_of_the_cursor() {
    let mut app = opened(permission_wait());
    let before = screen(&mut app, 120, 40);
    key(&mut app, KeyCode::Up);
    assert_eq!(screen(&mut app, 120, 40), before);
}

#[test]
fn page_keys_switch_the_form_from_a_folded_question() {
    let mut app = opened(with_long_question(asking(), 12));
    key(&mut app, KeyCode::Up);
    assert!(screen(&mut app, 120, 40).contains("> linia 1 pytania"));
    assert_eq!(shown(&app), Some(PanelFormKind::Answer));

    key(&mut app, KeyCode::PageDown);

    assert_eq!(shown(&app), Some(PanelFormKind::Chat));
}

// -- rows and keys -----------------------------------------------------------

/// The rows of `drawn` that hold the panel's marker and nothing else, or only
/// the divider of its list.
fn blank_panel_rows(drawn: &str) -> Vec<String> {
    drawn
        .lines()
        .filter(|row| {
            let text: String = row.chars().skip_while(|c| *c != '│').collect();
            let inner = text.trim_end_matches(['│', ' ']);
            let tail = inner.trim_start_matches(['│', ' ']);
            text.contains("│││") && tail.is_empty()
        })
        .map(str::to_string)
        .collect()
}

#[test]
fn the_exit_form_takes_only_the_rows_it_needs_and_has_no_scroll_keys() {
    let mut app = loaded(working_with_exits());
    choose_exit_choice(&mut app);
    let before = screen(&mut app, 120, 40);
    assert!(before.contains("abandon → cancelled"), "{before}");
    assert!(!before.contains("g/G"), "{before}");
    assert!(
        blank_panel_rows(&before).is_empty(),
        "no row holds only the panel's rules:\n{before}"
    );

    key(&mut app, KeyCode::Home);
    key(&mut app, KeyCode::End);
    key(&mut app, KeyCode::Char('g'));
    key(&mut app, KeyCode::Char('G'));
    assert_eq!(screen(&mut app, 120, 40), before);

    key(&mut app, KeyCode::Char('?'));
    let help = screen(&mut app, 120, 40);
    assert!(!help.contains("scroll the context"), "{help}");
}

// -- the Conductor tab: one waiting line, the answer on Progress ------------

mod conductor_tab {
    use super::*;
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    use narsor::tui::task_app::DetailTab;

    /// `task` loaded with the *Conductor* tab chosen and the keys on the list.
    fn on_conductor(task: TaskSummary) -> TaskApp {
        let mut app = app();
        app.load(listing(vec![titled(task, "NAR-12")], "c"));
        app.detail_mut().set_tab(DetailTab::Conductor);
        app
    }

    fn waits() -> TaskSummary {
        asking()
    }

    #[test]
    fn ae5_enter_on_a_waiting_task_opens_progress_with_the_panel_focused() {
        let mut app = on_conductor(waits());

        key(&mut app, KeyCode::Enter);

        assert_eq!(app.detail().tab(), DetailTab::Progress);
        assert!(app.panel_focused());
    }

    #[test]
    fn ae4_forms_alone_are_no_wait_no_line_and_enter_stays_on_conductor() {
        let mut app = on_conductor(working_with_exits());
        assert!(app.list().selected().unwrap().attention.is_empty());

        key(&mut app, KeyCode::Enter);

        assert_eq!(app.detail().tab(), DetailTab::Conductor);
        assert!(!app.panel_focused());
        let drawn = screen(&mut app, 120, 40);
        assert!(!drawn.contains("answer on Progress"), "{drawn}");
        assert!(!drawn.contains("[TAB]"), "no folded panel either: {drawn}");
    }

    #[test]
    fn the_line_follows_the_waits_of_the_task_without_a_key() {
        let mut app = on_conductor(waits());
        key(&mut app, KeyCode::Enter);
        app.detail_mut().set_tab(DetailTab::Conductor);
        let drawn = screen(&mut app, 120, 40);
        assert!(
            drawn.contains("? The agent waits for your answer · review_scope ·"),
            "{drawn}"
        );
        assert!(drawn.contains("answer on Progress"), "{drawn}");

        let approval = with_panel(waiting_on(
            with_pending(running(), question()),
            AttentionKind::Approval,
            "w2",
            Some("review_scope"),
        ));
        app.load(listing(vec![titled(approval, "NAR-12")], "d"));
        let drawn = screen(&mut app, 120, 40);
        assert!(drawn.contains(" · 1/2 · answer on Progress"), "{drawn}");

        app.load(listing(vec![titled(working_with_exits(), "NAR-12")], "e"));
        assert!(!screen(&mut app, 120, 40).contains("answer on Progress"));
    }

    #[test]
    fn a_wait_whose_content_has_not_arrived_says_only_that_the_task_waits() {
        let task = with_panel(waiting_on(
            running(),
            AttentionKind::Question,
            "w1",
            Some("review_scope"),
        ));
        let mut app = on_conductor(task);
        key(&mut app, KeyCode::Enter);
        app.detail_mut().set_tab(DetailTab::Conductor);

        let drawn = screen(&mut app, 120, 40);

        assert!(
            drawn.contains("? The task waits for you · review_scope ·"),
            "{drawn}"
        );
    }

    #[test]
    fn a_click_on_the_waiting_line_does_not_give_the_panel_the_keys() {
        let mut app = on_conductor(waits());
        key(&mut app, KeyCode::Enter);
        app.detail_mut().set_tab(DetailTab::Conductor);
        let drawn = screen(&mut app, 120, 40);
        let (row, line) = drawn
            .lines()
            .enumerate()
            .find(|(_, line)| line.contains("answer on Progress"))
            .expect("the waiting line");
        let column = line.chars().position(|c| c == '?').expect("its glyph");

        app.on_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: column as u16,
            row: row as u16,
            modifiers: KeyModifiers::NONE,
        });

        assert_eq!(app.detail().tab(), DetailTab::Conductor);
        assert!(!app.panel_focused());
    }

    #[test]
    fn the_exit_choice_from_conductor_opens_the_action_form_on_progress() {
        let mut app = on_conductor(working_with_exits());

        choose_exit_choice(&mut app);

        assert_eq!(app.detail().tab(), DetailTab::Progress);
        assert!(app.panel_focused());
        assert_eq!(shown(&app), Some(PanelFormKind::Action));
    }

    #[test]
    fn an_exit_choice_that_cannot_open_leaves_the_operator_on_conductor() {
        // No panel from the server: the *Action* form cannot be shown.
        let mut task = working_with_exits();
        task.panel = None;
        let mut app = on_conductor(task);

        choose_exit_choice(&mut app);

        assert_eq!(app.detail().tab(), DetailTab::Conductor);
        assert!(!app.panel_focused());
        assert!(note(&app).contains("no longer available"), "{}", note(&app));
    }
}
