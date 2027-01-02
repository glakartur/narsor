//! The editor of a catalog set in the TUI (`N`, `E`): the three parts, the
//! consent of the fetch, the stale rows, the save and what follows it.
//!
//! The owner's computer is real, and the set is a real git repository (see
//! `set_editor.rs`); the keys are those of a person.

use std::fs;

use crossterm::event::KeyCode;
use narsor::tui::task_app::TaskApp;

use crate::catalogue_approval::{fill_with_set, Computer, Instance, SetRepository, TempDir};
use crate::set_editor::{owner, SET_URL};
use crate::tui_english_sweep::assert_english;
use crate::tui_state::task_app_catalogue::{app_on, opened, press};

fn sets_file(a: &Computer) -> String {
    fs::read_to_string(a.folder.join("catalog-sets.yaml")).unwrap_or_default()
}

fn said(app: &TaskApp) -> String {
    app.notifier()
        .latest()
        .map(|it| it.text.clone())
        .unwrap_or_default()
}

fn editor_labels(app: &TaskApp) -> Vec<String> {
    let editor = app
        .catalogue_dialog()
        .unwrap()
        .editor()
        .expect("the editor");
    let items = editor.chooser().items();
    items.iter().map(|item| item.label.clone()).collect()
}

/// Enter on the list: into the fields of the highlighted row.
fn enter(app: &mut TaskApp) {
    press(app, KeyCode::Enter);
}

/// Types `text` into the field that has the keys, and moves on with `Enter`.
fn fill_field(app: &mut TaskApp, text: &str) {
    app.on_paste(text);
    enter(app);
}

/// `N`, then the values of the new set `team`; `Enter` on the last field
/// reads the set file.
async fn new_set_form(app: &mut TaskApp) {
    press(app, KeyCode::Char('N'));
    app.drain_jobs().await;
    assert!(app.catalogue_dialog().unwrap().editor().is_some());
    enter(app);
    fill_field(app, "team");
    fill_field(app, SET_URL);
    enter(app); // no ref
    fill_field(app, "narsor-set.yaml");
    enter(app); // no credentials: the last field reads
}

/// Moves the highlight of the list to the row whose label starts with
/// `label`.
fn highlight(app: &mut TaskApp, label: &str) {
    let labels = editor_labels(app);
    let target = labels
        .iter()
        .position(|it| it.starts_with(label))
        .unwrap_or_else(|| panic!("no row {label:?} in {labels:?}"));
    for _ in 0..labels.len() {
        press(app, KeyCode::Up);
    }
    for _ in 0..target {
        press(app, KeyCode::Down);
    }
}

#[tokio::test]
async fn e_on_local_or_a_removed_set_names_the_reason_and_opens_nothing() {
    let root = TempDir::new();
    let instance = Instance::start(root.0.join("server")).await;
    let set = SetRepository::new(&root.0);
    let computer = Computer::at(
        &root.0,
        "a",
        "https://narsor.example.com",
        instance,
        Some(set),
    );
    fill_with_set(&computer);
    crate::catalogue_approval::fetch_set(&computer).await;
    computer.approve_all().await;
    computer.write("catalog-sets.yaml", "sets: {}\n");
    let mut app = app_on(&computer, None);
    opened(&mut app).await;

    press(&mut app, KeyCode::Char('E'));
    app.drain_jobs().await;
    assert!(
        said(&app).contains("local is your own catalogue"),
        "{}",
        said(&app)
    );
    assert!(app.catalogue_dialog().unwrap().editor().is_none());

    press(&mut app, KeyCode::Down);
    assert_eq!(
        app.catalogue_dialog().unwrap().selected_source(),
        Some("team")
    );
    press(&mut app, KeyCode::Char('E'));
    app.drain_jobs().await;
    assert!(
        said(&app).contains("no longer in catalog-sets.yaml"),
        "{}",
        said(&app)
    );
    assert!(app.catalogue_dialog().unwrap().editor().is_none());
    assert_english("the set editor", &said(&app));
}

#[tokio::test]
async fn a_new_set_asks_the_consent_lists_its_slots_and_is_saved_not_approved() {
    let (_root, _instance, repository, a) = owner().await;
    a.write("catalog-sets.yaml", "# our sets\nsets: {}\n");
    write_home(&a, "agents.md", "be kind\n");
    let mut app = app_on(&a, None);
    opened(&mut app).await;

    new_set_form(&mut app).await;
    app.drain_jobs().await;
    let editor = app.catalogue_dialog().unwrap().editor().unwrap();
    assert!(
        editor.question().unwrap().contains("May git fetch"),
        "{:?}",
        editor.question()
    );
    assert_eq!(
        repository.fetches(),
        0,
        "nothing is fetched before the consent"
    );

    press(&mut app, KeyCode::Char('y'));
    app.drain_jobs().await;
    assert_eq!(repository.fetches(), 1);
    let labels = editor_labels(&app);
    assert!(
        labels.iter().any(|it| it == "slot lint.agents"),
        "{labels:?}"
    );
    assert!(
        labels.iter().any(|it| it == "slot lint.notes"),
        "{labels:?}"
    );

    // Part 2: a required slot without a file keeps the form and the file.
    highlight(&mut app, "Save the set");
    enter(&mut app);
    app.drain_jobs().await;
    let editor = app
        .catalogue_dialog()
        .unwrap()
        .editor()
        .expect("the form stays");
    assert!(
        editor.report().contains("local_files.lint.agents"),
        "{}",
        editor.report()
    );
    assert_eq!(sets_file(&a), "# our sets\nsets: {}\n");

    highlight(&mut app, "slot lint.agents");
    enter(&mut app);
    fill_field(&mut app, "~/agents.md");
    highlight(&mut app, "Save the set");
    enter(&mut app);
    app.drain_jobs().await;

    // The entry is written as text; the comment stays; the set is not approved.
    let file = sets_file(&a);
    assert!(file.starts_with("# our sets\n"), "{file}");
    assert!(file.contains("  team:\n"), "{file}");
    assert!(file.contains("agents: ~/agents.md"), "{file}");
    let dialog = app.catalogue_dialog().unwrap();
    assert!(dialog.editor().is_none());
    assert_eq!(dialog.actions_title(), " Actions · team ");
    let entries: Vec<&str> = dialog
        .chooser()
        .items()
        .iter()
        .map(|item| item.label.as_str())
        .collect();
    assert!(
        entries.iter().any(|it| it.starts_with("Check team")),
        "{entries:?}"
    );
    assert!(
        entries.iter().any(|it| it.starts_with("Approve team")),
        "{entries:?}"
    );
    assert_english("the set editor", &said(&app));
}

fn write_home(a: &Computer, path: &str, text: &str) {
    crate::catalogue_approval::write(&a.home, path, text);
}

#[tokio::test]
async fn a_changed_ref_makes_the_rows_stale_until_the_next_read() {
    let (_root, _instance, _repository, a) = owner().await;
    write_home(&a, "agents.md", "be kind\n");
    let mut app = app_on(&a, None);
    opened(&mut app).await;
    new_set_form(&mut app).await;
    app.drain_jobs().await;
    press(&mut app, KeyCode::Char('y'));
    app.drain_jobs().await;
    highlight(&mut app, "slot lint.agents");
    enter(&mut app);
    fill_field(&mut app, "~/agents.md");

    // A new ref: the rows are from the earlier read, and Save says so.
    highlight(&mut app, "Set");
    enter(&mut app);
    enter(&mut app); // prefix
    enter(&mut app); // url
    fill_field(&mut app, "main");
    press(&mut app, KeyCode::Esc);
    let editor = app.catalogue_dialog().unwrap().editor().unwrap();
    assert!(editor.is_stale());
    let save = editor.chooser().items().last().unwrap();
    assert!(
        save.unavailable
            .as_deref()
            .unwrap()
            .contains("read the set file again"),
        "{:?}",
        save.unavailable
    );

    // The next read keeps the typed path, and Save is there again.
    highlight(&mut app, "Read the set file");
    enter(&mut app);
    app.drain_jobs().await;
    // A new ref is a new fetch: it asks again.
    assert!(app
        .catalogue_dialog()
        .unwrap()
        .editor()
        .unwrap()
        .question()
        .is_some());
    press(&mut app, KeyCode::Char('y'));
    app.drain_jobs().await;
    let editor = app.catalogue_dialog().unwrap().editor().unwrap();
    assert!(!editor.is_stale());
    let index = editor_labels(&app)
        .iter()
        .position(|it| it == "slot lint.agents")
        .unwrap();
    assert_eq!(editor.chooser().fields_of(index)[0].value(), "~/agents.md");
    assert_eq!(editor.chooser().items().last().unwrap().unavailable, None);
}

#[tokio::test]
async fn a_file_changed_on_the_disk_refuses_the_save_and_esc_closes_without_writing() {
    let (_root, _instance, _repository, a) = owner().await;
    write_home(&a, "agents.md", "be kind\n");
    let mut app = app_on(&a, None);
    opened(&mut app).await;
    new_set_form(&mut app).await;
    app.drain_jobs().await;
    press(&mut app, KeyCode::Char('y'));
    app.drain_jobs().await;
    highlight(&mut app, "slot lint.agents");
    enter(&mut app);
    fill_field(&mut app, "~/agents.md");

    let theirs =
        "sets:\n  other:\n    url: https://git.example.com/o.git\n    file: narsor-set.yaml\n";
    a.write("catalog-sets.yaml", theirs);
    highlight(&mut app, "Save the set");
    enter(&mut app);
    app.drain_jobs().await;

    let editor = app
        .catalogue_dialog()
        .unwrap()
        .editor()
        .expect("the values stay");
    assert!(
        editor.report().contains("changed on the disk"),
        "{}",
        editor.report()
    );
    assert_eq!(
        sets_file(&a),
        theirs,
        "the file of the other editor is kept"
    );

    // `Esc` on the list closes the editor, and nothing was written.
    press(&mut app, KeyCode::Esc);
    assert!(app.catalogue_dialog().unwrap().editor().is_none());
    assert_eq!(sets_file(&a), theirs);
}

#[tokio::test]
async fn esc_while_the_save_runs_still_tells_the_saved_set_and_offers_its_actions() {
    let (_root, _instance, _repository, a) = owner().await;
    write_home(&a, "agents.md", "be kind\n");
    let mut app = app_on(&a, None);
    opened(&mut app).await;
    new_set_form(&mut app).await;
    app.drain_jobs().await;
    press(&mut app, KeyCode::Char('y'));
    app.drain_jobs().await;
    highlight(&mut app, "slot lint.agents");
    enter(&mut app);
    fill_field(&mut app, "~/agents.md");

    highlight(&mut app, "Save the set");
    enter(&mut app);
    press(&mut app, KeyCode::Esc);
    app.drain_jobs().await;

    assert!(sets_file(&a).contains("  team:\n"), "{}", sets_file(&a));
    let dialog = app.catalogue_dialog().unwrap();
    assert!(dialog.editor().is_none());
    assert_eq!(dialog.actions_title(), " Actions · team ");
    assert!(said(&app).contains("team is saved"), "{}", said(&app));
}

#[tokio::test]
async fn a_secret_row_shows_its_state_and_draws_a_typed_value_as_dots_only() {
    let (_root, _instance, _repository, a) = owner().await;
    // A credential of the set is a secret of the runner.
    let mut app = app_on(&a, None);
    opened(&mut app).await;
    press(&mut app, KeyCode::Char('N'));
    app.drain_jobs().await;
    enter(&mut app);
    fill_field(&mut app, "team");
    fill_field(&mut app, SET_URL);
    enter(&mut app);
    fill_field(&mut app, "narsor-set.yaml");
    fill_field(&mut app, "gitlab-token");
    app.drain_jobs().await;
    press(&mut app, KeyCode::Char('y'));
    app.drain_jobs().await;

    highlight(&mut app, "secret gitlab-token");
    enter(&mut app);
    app.on_paste("s3cret-marker");
    let page = draw(&mut app, 100, 40);
    let editor = app.catalogue_dialog().unwrap().editor().unwrap();
    let shown = format!("{editor:?}");

    assert_english("the set editor", &page);
    assert!(page.contains("Part 3 of 3"), "{page}");
    assert!(page.contains("•••••••••••••"), "{page}");
    assert!(!page.contains("s3cret-marker"), "{page}");
    assert!(!shown.contains("s3cret-marker"), "{shown}");
    // The instance cannot be reached here: the value is not stored, the
    // answer says so, and the value is in no text of the view.
    enter(&mut app);
    app.drain_jobs().await;
    let editor = app.catalogue_dialog().unwrap().editor().unwrap();
    assert!(
        editor.report().contains("was not stored"),
        "{}",
        editor.report()
    );
    assert!(!editor.report().contains("s3cret-marker"));
    assert!(!said(&app).contains("s3cret-marker"), "{}", said(&app));
    assert!(!format!("{editor:?}").contains("s3cret-marker"));

    let labels = editor_labels(&app);
    for part in [
        "Set",
        "Read the set file",
        "slot lint.agents",
        "secret gitlab-token",
        "Save the set",
    ] {
        assert!(labels.iter().any(|it| it == part), "{part}: {labels:?}");
    }
}

fn draw(app: &mut TaskApp, width: u16, height: u16) -> String {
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
    let rows = buffer.content().chunks(usize::from(width));
    rows.map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>() + "\n")
        .collect()
}
