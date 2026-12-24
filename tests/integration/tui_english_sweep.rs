//! Every text that the TUI draws for a person is English: the task list, the
//! tabs of the details, the answer panel, the history, the repositories, the
//! automations and the help are rendered, and no Polish letter or Polish word
//! may be on any screen. Text that a person or an agent wrote (a gate question)
//! is shown as written, so the sweep uses English fixtures; one test proves
//! that a Polish question stays Polish with English labels around it.

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::style::Color;
use ratatui::Terminal;
use serde_json::json;

use narsor::api::ApiClient;
use narsor::controller_protocol::{
    ExecutionEventsResponse, ExecutionEventsSource, ObserverQueueListResponse, ObserverQueueView,
};
use narsor::tui::style::Styles;
use narsor::tui::task_app::detail::DetailRead;
use narsor::tui::task_app::list::{PendingRow, PendingState};
use narsor::tui::task_app::{layout, DetailTab, TaskApp};
use narsor_engine::domain::ExecutionStatus;
use narsor_engine::engine::PositionStatus;
use narsor_engine::orchestration::RunnerState;
use narsor_protocol::panel::field_label;

use crate::task_app_support::{
    archived, archived_step, archived_timeline, at, execution_events, interrupted, listing,
    position, queued, registry, repository, task, timeline, titled, with_conductor,
    with_controller, with_owner_folder, with_panel, with_pending, with_runner,
};

/// The wire keys that keep their Polish value on purpose.
const FIXED_KEYS: [&str; 5] = [
    "Wiadomość dla agenta",
    "Komentarz dla agenta",
    "Wzorzec polecenia",
    "variables (klucz=wartość)",
    "komentarz",
];

/// The question of the recorded wait that the answer panel shows. A person or
/// an agent wrote it, so it is shown as written.
const QUESTION: &str = "Która wersja API?";

/// Polish words that have no Polish letter.
const POLISH_WORDS: &[&str] = &[
    "zadanie",
    "zadania",
    "krok",
    "kroku",
    "kroki",
    "jest",
    "nie",
    "czeka",
    "odpowiedz",
    "uruchom",
    "brak",
    "wybierz",
    "napisz",
    "zatwierdz",
    "uzasadnienie",
    "wpis",
    "wpisy",
    "taski",
    "historia",
    "repozytoria",
    "repozytorium",
    "automatyzacje",
    "przebieg",
    "rozmowa",
    "zdarzenia",
    "dyrygent",
    "akcje",
    "pomoc",
    "szkic",
    "wymagane",
    "opis",
    "temu",
    "sprzed",
    "razem",
    "sloty",
    "konfiguracja",
    "lista",
    "kolejka",
    "potwierdz",
    "odrzuc",
    "wyslij",
    "gotowe",
    "dodaj",
    "usun",
];

fn is_polish(text: &str) -> bool {
    let mut text = text.replace(QUESTION, "");
    for key in FIXED_KEYS {
        text = text.replace(key, "");
    }
    if text.chars().any(|c| "ąćęłńóśźżĄĆĘŁŃÓŚŹŻ".contains(c)) {
        return true;
    }
    let lower = text.to_lowercase();
    lower
        .split(|c: char| !c.is_alphanumeric())
        .any(|word| POLISH_WORDS.contains(&word))
}

/// Fails on the first screen line that holds a Polish letter or word.
pub(crate) fn assert_english(view: &str, screen: &str) {
    for line in screen.lines() {
        assert!(
            !is_polish(line),
            "{view}: a Polish text on screen:\n{line}\n\n{screen}"
        );
    }
}

fn app() -> TaskApp {
    TaskApp::new(
        ApiClient::new("127.0.0.1:9".parse().unwrap(), "token"),
        "local",
        None,
    )
}

fn press(app: &mut TaskApp, code: KeyCode) {
    app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
}

fn key(app: &mut TaskApp, character: char) {
    press(app, KeyCode::Char(character));
}

fn alt(app: &mut TaskApp, character: char) {
    app.on_key(KeyEvent::new(KeyCode::Char(character), KeyModifiers::ALT));
}

fn draw(app: &mut TaskApp, width: u16, height: u16, colours: bool) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("a test terminal");
    terminal
        .draw(|frame| layout::render(frame, app, &Styles::new(!colours), Instant::now()))
        .expect("draw");
    terminal.backend().buffer().clone()
}

fn text_of(buffer: &Buffer) -> String {
    let width = usize::from(buffer.area.width);
    buffer
        .content()
        .chunks(width)
        .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

fn screen(app: &mut TaskApp) -> String {
    text_of(&draw(app, 140, 40, false))
}

/// A task that waits on the recorded question of an agent.
fn asking() -> TaskApp {
    let form = json!({
        "execution_id": "exec-1",
        "state_id": "review_scope",
        "action_execution_id": "act-7",
        "instruction": QUESTION,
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
    press(&mut app, KeyCode::Enter);
    app
}

fn running_app() -> TaskApp {
    let mut app = app();
    let running = with_conductor(with_runner(
        with_controller(task("a", "running", 1)),
        ExecutionStatus::Running,
        "review",
    ));
    app.load(listing(
        vec![
            titled(running, "NAR-12 Orders API change"),
            titled(queued("b", 2), "NAR-14"),
            titled(interrupted("c", RunnerState::Running, 1, true), "NAR-15"),
        ],
        "c",
    ));
    let positions = ["plan", "edit", "review"]
        .into_iter()
        .map(|state| {
            let status = if state == "review" {
                PositionStatus::InProgress
            } else {
                PositionStatus::Succeeded
            };
            position(state, status)
        })
        .collect();
    app.on_detail_read(
        "a",
        1,
        DetailRead::Timeline(Ok(timeline("a", positions, Some("review #1")))),
    );
    app.on_detail_read(
        "a",
        1,
        DetailRead::Events {
            after: 0,
            result: Ok(ExecutionEventsResponse::Available {
                events: execution_events(3),
                has_more: true,
                source: ExecutionEventsSource::Runner,
            }),
        },
    );
    app
}

#[test]
fn the_main_views_and_their_help_show_no_polish() {
    // The task list, with a task that was not sent and one that is being sent.
    let mut app = running_app();
    for (id, state) in [("p1", PendingState::Sending), ("p2", PendingState::NotSent)] {
        app.list_mut().push_pending(PendingRow {
            task_id: id.to_string(),
            title: format!("Pending {id}"),
            state,
            reason: Some("connection refused".to_string()),
        });
    }
    assert_english("task list", &screen(&mut app));
    key(&mut app, '?');
    assert_english("help of the task list", &screen(&mut app));
    press(&mut app, KeyCode::Esc);

    // The tabs of the details of a running task.
    let mut app = running_app();
    press(&mut app, KeyCode::Enter);
    for tab in DetailTab::ALL {
        app.detail_mut().set_tab(tab);
        assert_english(tab.title(), &screen(&mut app));
        key(&mut app, '?');
        assert_english(&format!("help of {}", tab.title()), &screen(&mut app));
        press(&mut app, KeyCode::Esc);
    }

    // The answer panel, with its help and the view menu.
    let mut app = asking();
    assert_english("answer panel", &screen(&mut app));
    key(&mut app, '?');
    assert_english("help of the answer panel", &screen(&mut app));
    press(&mut app, KeyCode::Esc);
    alt(&mut app, '0');
    assert_english("view menu", &screen(&mut app));

    // The history, the repositories and the automations.
    let mut app = running_app();
    app.open_history(listing(vec![archived("old", "NAR-9", 5)], "c"));
    app.on_history_timeline(
        "old",
        Ok(archived_timeline(
            "old",
            vec![archived_step("plan", "claude-code", "sonnet", 0.5)],
        )),
    );
    assert_english("history", &screen(&mut app));
    key(&mut app, '?');
    assert_english("help of the history", &screen(&mut app));
    press(&mut app, KeyCode::Esc);

    let mut app = with_owner_folder(running_app());
    app.open_repositories(registry(vec![
        repository("narsor", "git@github.com:acme/narsor.git"),
        repository("docs", "git@github.com:acme/docs.git"),
    ]));
    assert_english("repositories", &screen(&mut app));
    key(&mut app, 'a');
    assert_english("the form that adds a repository", &screen(&mut app));
    press(&mut app, KeyCode::Esc);
    key(&mut app, '?');
    assert_english("help of the repositories", &screen(&mut app));
    press(&mut app, KeyCode::Esc);

    let mut app = running_app();
    let queues: ObserverQueueListResponse = serde_json::from_value(json!({
        "queues": [{ "queue": "mr-review", "automations": ["gitlab-mr"], "entries": 1 }],
        "problems": [{ "file": "queues/triage.yaml", "reason": "unknown field `mod`" }],
    }))
    .expect("a queue listing");
    app.open_queues(queues);
    let queue: ObserverQueueView = serde_json::from_value(json!({
        "queue": "mr-review",
        "automations": [{ "automation": "gitlab-mr", "scripts": ["check"], "state": "active" }],
        "entries": [{
            "entry_id": "entry-1",
            "task_id": "task-1",
            "step": "review_work",
            "episode": "input-1",
            "started_at": at(),
            "params": {},
            "automations": [{ "automation": "gitlab-mr", "running": true }],
        }],
    }))
    .expect("a queue view");
    app.show_queue(queue);
    assert_english("automations", &screen(&mut app));
    key(&mut app, '?');
    assert_english("help of the automations", &screen(&mut app));
}

#[test]
fn a_question_written_in_polish_stays_polish_with_english_labels_around_it() {
    let mut app = asking();
    let shown = screen(&mut app);

    assert!(
        shown.contains(QUESTION),
        "the question is shown as written:\n{shown}"
    );
    assert!(
        shown.contains(field_label("answer")),
        "the labels are English:\n{shown}"
    );
    assert_english("the panel around the question", &shown);
}

#[test]
fn a_task_that_was_not_sent_shows_its_label_with_the_problem_style() {
    let mut app = app();
    for (id, state) in [("p1", PendingState::Sending), ("p2", PendingState::NotSent)] {
        app.list_mut().push_pending(PendingRow {
            task_id: id.to_string(),
            title: format!("Pending {id}"),
            state,
            reason: None,
        });
    }
    let buffer = draw(&mut app, 140, 40, true);
    let colour_of = |label: &str| -> Color {
        let width = usize::from(buffer.area.width);
        let text = text_of(&buffer);
        let at = text
            .lines()
            .enumerate()
            .find_map(|(y, line)| {
                line.find(label)
                    .map(|byte| (line[..byte].chars().count(), y))
            })
            .unwrap_or_else(|| panic!("{label:?} is not shown:\n{text}"));
        assert!(at.0 < width);
        buffer[(at.0 as u16, at.1 as u16)].fg
    };

    let problem = Styles::new(false).of(narsor::tui::style::Role::Problem).fg;
    assert_eq!(colour_of("not sent"), problem.unwrap_or(Color::Reset));
    assert_ne!(colour_of("sending"), colour_of("not sent"));
}
