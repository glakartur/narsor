//! Render tests for the TUI building blocks (U7): the chooser, the shortcut
//! bar and help, the connection indicator and the colour rules.
//!
//! Frames are drawn on a `TestBackend` and read back flattened, row by row,
//! the way `tests/tui_state.rs` reads the older views. Nothing here starts a
//! daemon.

use std::fs;
use std::ops::Range;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use ratatui::backend::TestBackend;
use ratatui::buffer::{Buffer, Cell};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};
use ratatui::widgets::Paragraph;
use ratatui::Terminal;

use narsor::tui::chooser::{self, Chooser, ChooserField, ChooserItem};
use narsor::tui::connection::Connection;
use narsor::tui::keymap::{self, Context};
use narsor::tui::style::{SelectionMarks, Styles};
use narsor::tui::task_app::{layout, TaskApp};

fn draw(width: u16, height: u16, paint: impl FnOnce(&mut ratatui::Frame)) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("a test terminal");
    terminal.draw(paint).expect("draw");
    terminal.backend().buffer().clone()
}

fn rows(buffer: &Buffer) -> Vec<String> {
    let width = usize::from(buffer.area.width);
    buffer.content().chunks(width).map(text_of).collect()
}

/// The text of a row of cells. The cell after a wide symbol (an emoji) is
/// filler the terminal never draws, so it is no part of the text.
fn text_of(row: &[Cell]) -> String {
    let mut text = String::new();
    let mut covered = 0;
    for cell in row {
        if covered > 0 {
            covered -= 1;
            continue;
        }
        text.push_str(cell.symbol());
        covered = ratatui::text::Span::raw(cell.symbol())
            .width()
            .saturating_sub(1);
    }
    text
}

fn screen(buffer: &Buffer) -> String {
    rows(buffer).join("\n")
}

/// The cells drawn reversed: the cursor, which is a style of the cell it
/// stands on and no character of the text.
fn cursor_cells(buffer: &Buffer) -> Vec<(u16, u16)> {
    let width = buffer.area.width;
    buffer
        .content()
        .iter()
        .enumerate()
        .filter(|(_, cell)| cell.modifier.contains(Modifier::REVERSED))
        .map(|(index, _)| (index as u16 % width, index as u16 / width))
        .collect()
}

/// Whether the cursor stands in the cell right after `text` on its row.
fn cursor_follows(buffer: &Buffer, text: &str) -> bool {
    let rows = rows(buffer);
    let Some((y, row)) = rows.iter().enumerate().find(|(_, row)| row.contains(text)) else {
        return false;
    };
    let end = row
        .find(text)
        .map(|byte| row[..byte].chars().count() + text.chars().count());
    end.is_some_and(|x| cursor_cells(buffer).contains(&(x as u16, y as u16)))
}

fn row_of(buffer: &Buffer, needle: &str) -> usize {
    rows(buffer)
        .iter()
        .position(|row| row.contains(needle))
        .unwrap_or_else(|| panic!("{needle:?} is not on the screen:\n{}", screen(buffer)))
}

/// The symbol and the colour of the cell at column `x`, row `y`.
fn cell_at(buffer: &Buffer, x: u16, y: u16) -> (String, Color) {
    let cell = &buffer[(x, y)];
    (cell.symbol().to_string(), cell.fg)
}

/// Whether the cell at column `x`, row `y` is bold.
fn bold_at(buffer: &Buffer, x: u16, y: u16) -> bool {
    buffer[(x, y)].modifier.contains(Modifier::BOLD)
}

/// The column of the first `symbol` in row `y` at or after column `from`.
fn column_of(buffer: &Buffer, y: u16, from: u16, symbol: &str) -> Option<u16> {
    (from..buffer.area.width).find(|&x| buffer[(x, y)].symbol() == symbol)
}

/// The column at which `needle` starts in row `y`, counted in cells.
fn column_in(buffer: &Buffer, y: usize, needle: &str) -> u16 {
    let row = &rows(buffer)[y];
    let byte = row
        .find(needle)
        .unwrap_or_else(|| panic!("{needle:?} is not in row {y}:\n{}", screen(buffer)));
    u16::try_from(row[..byte].chars().count()).expect("a column")
}

/// The cells of row `y` in `columns`.
fn row_cells(buffer: &Buffer, y: u16, columns: Range<u16>) -> impl Iterator<Item = &Cell> {
    columns.map(move |x| &buffer[(x, y)])
}

/// Whether none of `cells` is in reverse video, which a selection never
/// uses (R7).
fn none_reversed<'a>(cells: impl IntoIterator<Item = &'a Cell>) -> bool {
    cells
        .into_iter()
        .all(|cell| !cell.modifier.contains(Modifier::REVERSED))
}

/// Whether `cells` are drawn without colour: every foreground is the
/// terminal's own, and the only background is the fill behind a selected
/// row ([`Styles::selection_fill`]), which `styles` draws in both modes.
fn no_colour_but_the_selection_fill<'a>(
    cells: impl IntoIterator<Item = &'a Cell>,
    styles: &Styles,
) -> bool {
    let fill = styles.selection_fill().bg.unwrap_or(Color::Reset);
    cells
        .into_iter()
        .all(|cell| cell.fg == Color::Reset && [Color::Reset, fill].contains(&cell.bg))
}

/// The selection marks: thin, in the focus role where the keys are
/// (`focused`), in colour or — with `no_color` — in weight only.
fn marks(focused: bool, no_color: bool) -> SelectionMarks {
    Styles::new(no_color).selection_marks(focused)
}

/// Whether `cell` is `symbol` in the look of `marks`: their colour, or their
/// weight without colour.
fn is_mark(cell: &Cell, symbol: &str, marks: SelectionMarks) -> bool {
    cell.symbol() == symbol
        && cell.fg == marks.style.fg.unwrap_or(Color::Reset)
        && cell.modifier.contains(marks.style.add_modifier)
}

/// Whether row `y` is a rule of `marks` over every one of `columns`.
fn is_rule(buffer: &Buffer, y: u16, columns: Range<u16>, marks: SelectionMarks) -> bool {
    row_cells(buffer, y, columns).all(|cell| is_mark(cell, marks.rule, marks))
}

/// Asserts the item whose content starts at column `x` of row `y` and is
/// `lines` rows high is bracketed with `marks` (R8, R12, R14): the bar two
/// columns left of each of its lines and a blank column after it, and a rule
/// from the bar's column — the list's first — up to `rule_end` in the row
/// directly above and the row directly below. The bar and the rules are in
/// rows of their own, so they never touch. Nothing in the bracket is
/// reversed (R7).
fn assert_bracket(
    buffer: &Buffer,
    (x, y): (u16, u16),
    lines: u16,
    rule_end: u16,
    marks: SelectionMarks,
) {
    let screen = screen(buffer);
    for row in y..y + lines {
        assert!(
            is_mark(&buffer[(x - 2, row)], marks.bar, marks),
            "bar in row {row}:\n{screen}"
        );
        assert_eq!(
            buffer[(x - 1, row)].symbol(),
            " ",
            "gap in row {row}:\n{screen}"
        );
    }

    for row in [y - 1, y + lines] {
        assert!(
            is_rule(buffer, row, x - 2..rule_end, marks),
            "rule in row {row}:\n{screen}"
        );
    }
    assert!(
        (y - 1..=y + lines).all(|row| none_reversed(row_cells(buffer, row, x - 2..rule_end))),
        "nothing in the bracket is reversed:\n{screen}"
    );
}

fn assert_three_lines(screen: &str, first: &str, second: &str, third: &str) {
    let lines: Vec<String> = screen
        .lines()
        .map(|line| {
            line.chars()
                .skip(3)
                .take(usize::from(layout::LIST_WIDTH) - 4)
                .collect()
        })
        .collect();
    let at = lines
        .iter()
        .position(|line| line.starts_with(first))
        .unwrap_or_else(|| panic!("{first:?} is not in the list:\n{screen}"));
    assert!(lines[at + 1].starts_with(second), "{screen}");
    assert!(lines[at + 2].starts_with(third), "{screen}");
}

/// Asserts that the one-line item whose line starts with `needle` (e.g. a
/// chooser's `"2 revise"`) is the bracketed one, its rules checked from the
/// bar's column over the first four columns of the content: cyan — bold
/// without colour — when `focused`, grey — dim without colour — otherwise.
/// Nothing on its line is reversed (R7).
fn assert_bracketed(buffer: &Buffer, needle: &str, focused: bool, no_color: bool) {
    let y = row_of(buffer, needle);
    let x = column_in(buffer, y, needle);
    let y = u16::try_from(y).expect("a row");
    assert_bracket(buffer, (x, y), 1, x + 4, marks(focused, no_color));
    assert!(
        none_reversed(row_cells(buffer, y, 0..buffer.area.width)),
        "{needle:?}: nothing on the selected line is reversed:\n{}",
        screen(buffer)
    );
}

fn assert_action_number(buffer: &Buffer, needle: &str, number: usize) {
    let row = row_of(buffer, needle);
    let line = &rows(buffer)[row];
    assert!(line.contains(&format!("| {number} |")), "{line}");
}

/// The whole screen of `app`, `width`×`height`, in colour or — with
/// `no_color` — without.
fn draw_buffer(app: &mut TaskApp, width: u16, height: u16, no_color: bool) -> Buffer {
    draw(width, height, |frame| {
        layout::render(frame, app, &Styles::new(no_color), Instant::now())
    })
}

/// Asserts that the list entry whose line starts with `needle` is drawn
/// without the bar beside it.
fn assert_not_bracketed(buffer: &Buffer, needle: &str) {
    let y = row_of(buffer, needle);
    let x = column_in(buffer, y, needle);
    let y = u16::try_from(y).expect("a row");
    assert_eq!(
        buffer[(x - 2, y)].symbol(),
        " ",
        "{needle:?} has no bar:\n{}",
        screen(buffer)
    );
}

/// The corners of a rounded frame.
const ROUNDED: [&str; 4] = ["╭", "╮", "╰", "╯"];

/// The screen without its first two rows (the header and the frames' titles),
/// where a `▸` could only be a selection marker.
fn below_the_frame_title(buffer: &Buffer) -> String {
    rows(buffer)[2..].join("\n")
}

/// The corners of the frame from column `left` to `right`, rows `top` to
/// `bottom`, with their colours.
fn corners(buffer: &Buffer, left: u16, right: u16, top: u16, bottom: u16) -> Vec<(String, Color)> {
    vec![
        cell_at(buffer, left, top),
        cell_at(buffer, right, top),
        cell_at(buffer, left, bottom),
        cell_at(buffer, right, bottom),
    ]
}

/// Asserts the frame from `left` to `right` (rows 1 to `height - 2`, between
/// the header and the bar) has `shape` corners in `colour`.
fn assert_frame(buffer: &Buffer, left: u16, right: u16, shape: [&str; 4], colour: Color) {
    let bottom = buffer.area.height - 2;
    let found = corners(buffer, left, right, 1, bottom);
    let expected: Vec<(String, Color)> = shape
        .iter()
        .map(|corner| (corner.to_string(), colour))
        .collect();
    assert_eq!(
        found,
        expected,
        "frame {left}..={right}:\n{}",
        screen(buffer)
    );
}

fn review_chooser() -> Chooser {
    Chooser::new(vec![
        ChooserItem::new("approved", "Akceptuje wynik agenta."),
        ChooserItem::new(
            "revise",
            "Zakres wymaga poprawy. Agent planu wznowi swoją sesję z Twoim komentarzem.",
        )
        .resuming("plan")
        .recommended()
        .with_field(
            ChooserField::multiline("Comment to the agent")
                .required()
                .with_value("Include the migration"),
        ),
        ChooserItem::new("reject", "Odrzuca zadanie.").irreversible(),
    ])
    .selecting(1)
}

fn draw_chooser(width: u16, height: u16, chooser: &mut Chooser, styles: &Styles) -> Buffer {
    draw_chooser_focused(width, height, chooser, styles, true)
}

fn draw_chooser_focused(
    width: u16,
    height: u16,
    chooser: &mut Chooser,
    styles: &Styles,
    focused: bool,
) -> Buffer {
    draw(width, height, |frame| {
        chooser::render(
            frame,
            Rect::new(0, 0, width, height),
            chooser,
            styles,
            focused,
        )
    })
}

/// The chooser as the new task form draws it.
fn draw_form(width: u16, height: u16, chooser: &mut Chooser, styles: &Styles) -> Buffer {
    draw(width, height, |frame| {
        narsor::tui::task_app::new_task::render_chooser(
            frame,
            Rect::new(0, 0, width, height),
            chooser,
            styles,
            true,
        )
    })
}

/// Six plain entries, `out1` … `out6`, on the first.
fn six_outputs() -> Chooser {
    Chooser::new(
        (1..=6)
            .map(|index| ChooserItem::new(format!("out{index}"), format!("Exit {index}.")))
            .collect(),
    )
}

fn press_chooser(chooser: &mut Chooser, code: crossterm::event::KeyCode, times: usize) {
    for _ in 0..times {
        chooser.on_key(keymap::Key::code(code).to_event());
    }
}

mod chooser_render {
    use super::*;

    #[test]
    fn wide_area_puts_the_description_beside_the_list() {
        let mut chooser = review_chooser();
        let buffer = draw_chooser(100, 16, &mut chooser, &Styles::new(false));
        let screen = screen(&buffer);
        assert!(screen.contains("Actions") && screen.contains("Description"));
        assert!(screen.contains("2 revise ↩ ◆"), "{screen}");
        for marker in ["↩", "◆", "!"] {
            assert!(screen.contains(marker), "{marker} is missing:\n{screen}");
        }
        assert!(screen.contains("↩ returns to the agent: plan"));
        assert!(screen.contains("◆ conductor recommendation"));

        assert!(
            row_of(&buffer, "↩ returns to the agent") <= row_of(&buffer, "1 approved"),
            "list and description share rows when wide:\n{screen}"
        );
        assert!(screen.contains("Comment to the agent (required)"));
        assert!(screen.contains("> Include the migration"));
    }

    #[test]
    fn narrow_area_puts_the_description_under_the_list() {
        let mut chooser = review_chooser();
        let buffer = draw_chooser(40, 20, &mut chooser, &Styles::new(false));
        let list = row_of(&buffer, "reject");
        let description = row_of(&buffer, "Description");
        assert!(
            description > list,
            "the description pane starts below the last list row:\n{}",
            screen(&buffer)
        );
        assert!(screen(&buffer).contains("↩ returns to the agent: plan"));
        assert!(
            !rows(&buffer)[list].contains("Description"),
            "no pane beside the list when narrow"
        );
    }

    #[test]
    fn a_secret_field_draws_a_bullet_for_each_character_and_never_the_value() {
        let mut chooser = Chooser::new(vec![
            ChooserItem::new("give", "Give a value.").with_field(ChooserField::secret("value"))
        ]);
        chooser.on_key(keymap::Key::code(crossterm::event::KeyCode::Tab).to_event());
        for character in "xqz".chars() {
            chooser
                .on_key(keymap::Key::code(crossterm::event::KeyCode::Char(character)).to_event());
        }
        chooser.paste("jkw");

        let buffer = draw_chooser(60, 12, &mut chooser, &Styles::new(false));

        let row = rows(&buffer)[row_of(&buffer, "••••••")].trim().to_string();
        assert_eq!(row, "> ••••••");
        // The cursor is a cell after the last bullet, not a character.
        assert!(cursor_follows(&buffer, "••••••"), "{}", screen(&buffer));
    }

    #[test]
    fn the_cursor_shows_in_the_focused_field() {
        let mut chooser = review_chooser();
        chooser.on_key(keymap::Key::code(crossterm::event::KeyCode::Tab).to_event());
        let buffer = draw_chooser(100, 16, &mut chooser, &Styles::new(false));
        assert!(screen(&buffer).contains("> Include the migration"));
        assert!(
            !screen(&buffer).contains('▏'),
            "no cursor character in the text"
        );
        assert!(cursor_follows(&buffer, "> Include the migration"));
    }

    /// One entry with `field`, the keys in it, in the list layout or in the
    /// layout of a form of inputs.
    fn typing_into(field: ChooserField, inputs_layout: bool) -> Chooser {
        let chooser = Chooser::new(vec![ChooserItem::new("go", "Start.").with_field(field)]);
        let mut chooser = if inputs_layout {
            chooser.with_inputs_layout()
        } else {
            chooser
        };
        chooser.enter_fields();
        chooser
    }

    /// The chooser at 100×20, drawn by the layout it was built for.
    fn draw_typing(inputs_layout: bool, chooser: &mut Chooser) -> Buffer {
        let styles = Styles::new(false);
        if inputs_layout {
            draw_form(100, 20, chooser, &styles)
        } else {
            draw_chooser(100, 20, chooser, &styles)
        }
    }

    #[test]
    fn after_a_long_paste_the_field_shows_its_last_line_and_the_cursor() {
        let text: Vec<String> = (1..=200).map(|line| format!("linia {line}")).collect();
        for inputs_layout in [false, true] {
            let mut chooser = typing_into(ChooserField::multiline("prompt"), inputs_layout);
            assert!(chooser.paste(&text.join("\n")));
            let buffer = draw_typing(inputs_layout, &mut chooser);
            let screen = screen(&buffer);
            assert!(
                screen.contains("linia 200") && cursor_follows(&buffer, "linia 200"),
                "inputs layout {inputs_layout}:\n{screen}"
            );
        }
    }

    #[test]
    fn the_cursor_after_a_pasted_tab_is_after_the_text_it_follows() {
        for inputs_layout in [false, true] {
            for field in [
                ChooserField::multiline("prompt"),
                ChooserField::text("ticket"),
            ] {
                let mut chooser = typing_into(field, inputs_layout);
                assert!(chooser.paste("a\tb"));
                let buffer = draw_typing(inputs_layout, &mut chooser);
                let screen = screen(&buffer);
                assert!(
                    screen.contains("a   b") && cursor_follows(&buffer, "a   b"),
                    "inputs layout {inputs_layout}:\n{screen}"
                );
            }
        }
    }

    #[test]
    fn lines_pasted_into_a_one_line_field_draw_as_one_line() {
        for inputs_layout in [false, true] {
            let mut chooser = typing_into(ChooserField::text("ticket"), inputs_layout);
            assert!(chooser.paste("x\ny\r\nz"));
            let buffer = draw_typing(inputs_layout, &mut chooser);
            let screen = screen(&buffer);
            assert!(
                screen.contains("x y z") && cursor_follows(&buffer, "x y z"),
                "inputs layout {inputs_layout}:\n{screen}"
            );
            assert!(
                !rows(&buffer)
                    .iter()
                    .any(|row| row.trim_start().starts_with('y')),
                "{screen}"
            );
        }
    }

    #[test]
    fn an_unavailable_action_says_why_in_words() {
        let mut chooser =
            Chooser::new(vec![ChooserItem::new("pauza", "Wstrzymuje zadanie.")
                .unavailable("zadanie jest w kolejce")]);
        let buffer = draw_chooser(100, 10, &mut chooser, &Styles::new(true));
        assert!(screen(&buffer).contains("unavailable: zadanie jest w kolejce"));
    }

    #[test]
    fn text_from_outside_is_sanitised() {
        let mut chooser = Chooser::new(vec![ChooserItem::new(
            "ok\u{1b}[31mred",
            "line\u{7}one\u{1b}]0;title\u{7}",
        )
        .with_field(ChooserField::text("name\u{1b}[2J").with_value("v\u{1b}[0malue"))]);
        let buffer = draw_chooser(100, 12, &mut chooser, &Styles::new(false));
        assert!(
            buffer
                .content()
                .iter()
                .all(|cell| !cell.symbol().contains('\u{1b}')),
            "no escape reaches the terminal"
        );
        assert!(screen(&buffer).contains("line"));
    }

    #[test]
    fn the_selection_is_a_bracket_in_colour_and_in_no_color_and_markers_survive() {
        for no_color in [false, true] {
            for focused in [true, false] {
                let mut chooser = review_chooser();
                let styles = Styles::new(no_color);
                let buffer = draw_chooser_focused(100, 20, &mut chooser, &styles, focused);
                let screen = screen(&buffer);
                for marker in ["↩", "◆", "!"] {
                    assert!(
                        screen.contains(marker),
                        "NO_COLOR={no_color}: {marker} lost"
                    );
                }
                assert!(!screen.contains('▸'), "no cursor glyph:\n{screen}");
                assert_bracketed(&buffer, "2 revise", focused, no_color);
                assert_not_bracketed(&buffer, "1 approved");
                assert_not_bracketed(&buffer, "3 reject");
                assert!(
                    none_reversed(buffer.content()),
                    "NO_COLOR={no_color}: nothing is reversed"
                );
                if no_color {
                    assert!(
                        no_colour_but_the_selection_fill(buffer.content(), &styles),
                        "NO_COLOR draws no colour but the selection fill"
                    );
                }
            }
        }
    }

    /// The entries stack directly under the frame; only the highlighted one
    /// has a rule row above and below it.
    #[test]
    fn the_entries_stack_and_only_the_highlighted_one_has_rules() {
        let mut chooser = review_chooser();
        let buffer = draw_chooser(100, 20, &mut chooser, &Styles::new(false));
        let first = row_of(&buffer, "1 approved");
        assert_eq!(first, 1, "frame, entry:\n{}", screen(&buffer));
        assert_eq!(row_of(&buffer, "2 revise"), first + 2, "rule, entry");
        assert_eq!(row_of(&buffer, "3 reject"), first + 4, "rule, entry");
        press_chooser(&mut chooser, crossterm::event::KeyCode::Up, 1);
        let buffer = draw_chooser(100, 20, &mut chooser, &Styles::new(false));
        assert_eq!(row_of(&buffer, "1 approved"), 2, "rule, entry");
        assert_eq!(row_of(&buffer, "2 revise"), 4, "rule, entry");
        assert_eq!(row_of(&buffer, "3 reject"), 5, "adjacent to 2");
    }

    /// R12: with the keys in the fields the bracket on the list is grey.
    #[test]
    fn with_the_focus_in_the_fields_the_bracket_is_grey() {
        let mut chooser = review_chooser();
        press_chooser(&mut chooser, crossterm::event::KeyCode::Tab, 1);
        let buffer = draw_chooser(100, 20, &mut chooser, &Styles::new(false));
        assert_bracketed(&buffer, "2 revise", false, false);
    }

    /// R11, R17: a list longer than its pane scrolls inside it, and the
    /// highlighted entry is there with both of its rules.
    #[test]
    fn a_long_list_scrolls_inside_its_pane() {
        let mut chooser = six_outputs();
        // Three entries, the two rules, and the frame.
        let buffer = draw_chooser(100, 7, &mut chooser, &Styles::new(false));
        assert_bracketed(&buffer, "1 out1", true, false);
        assert!(!screen(&buffer).contains("out4"), "{}", screen(&buffer));
        press_chooser(&mut chooser, crossterm::event::KeyCode::Down, 4);
        let buffer = draw_chooser(100, 7, &mut chooser, &Styles::new(false));
        assert_bracketed(&buffer, "5 out5", true, false);
        assert!(!screen(&buffer).contains("1 out1"), "{}", screen(&buffer));
    }

    /// Stacked below 64 columns, the list keeps room for one entry with its
    /// bracket, and the description gives way first.
    #[test]
    fn stacked_the_list_keeps_one_bracketed_entry_and_the_description_shrinks() {
        let mut chooser = six_outputs();
        press_chooser(&mut chooser, crossterm::event::KeyCode::Down, 3);
        let roomy = draw_chooser(40, 24, &mut chooser, &Styles::new(false));
        assert_bracketed(&roomy, "4 out4", true, false);
        assert!(screen(&roomy).contains("Exit 4."), "{}", screen(&roomy));

        for height in [8, 5] {
            let buffer = draw_chooser(40, height, &mut chooser, &Styles::new(false));
            assert_bracketed(&buffer, "4 out4", true, false);
            let list_bottom = row_of(&buffer, "4 out4") + 2;
            assert!(
                rows(&buffer)[list_bottom].starts_with('╰'),
                "height {height}: the list pane ends under the bracket:\n{}",
                screen(&buffer)
            );
        }
    }

    /// Stacked, a description that would get less than three rows — a bare
    /// frame with nothing inside — gives them all to the list.
    #[test]
    fn stacked_a_description_without_room_for_a_line_is_left_out() {
        let mut chooser = six_outputs();
        press_chooser(&mut chooser, crossterm::event::KeyCode::Down, 3);
        for height in [6, 7] {
            let buffer = draw_chooser(40, height, &mut chooser, &Styles::new(false));
            let screen = screen(&buffer);
            assert_bracketed(&buffer, "4 out4", true, false);
            assert!(
                !screen.contains("Description"),
                "height {height}: no description frame:\n{screen}"
            );
            let last = usize::from(height) - 1;
            assert!(
                rows(&buffer)[last].starts_with('╰'),
                "height {height}: the list fills the area:\n{screen}"
            );
        }
    }

    /// R13: an entry that cannot be chosen stays grey when highlighted, and
    /// its bracket follows the focus like any other.
    #[test]
    fn a_highlighted_unavailable_entry_is_grey_inside_its_bracket() {
        for focused in [true, false] {
            let mut chooser = Chooser::new(vec![
                ChooserItem::new("wznów", "Wznawia zadanie."),
                ChooserItem::new("pauza", "Wstrzymuje zadanie.")
                    .unavailable("zadanie jest w kolejce"),
            ])
            .selecting(1);
            let styles = Styles::new(false);
            let buffer = draw_chooser_focused(100, 10, &mut chooser, &styles, focused);
            assert_bracketed(&buffer, "2 pauza", focused, false);
            let y = row_of(&buffer, "2 pauza");
            let x = column_in(&buffer, y, "pauza");
            let y = u16::try_from(y).unwrap();
            assert_eq!(cell_at(&buffer, x, y).1, Color::DarkGray, "grey label");
        }
    }

    /// R17: rebuilding the chooser over the same entries keeps the highlighted
    /// entry and where the list was scrolled.
    #[test]
    fn a_rebuild_keeps_the_selection_and_the_scroll() {
        let mut chooser = six_outputs();
        press_chooser(&mut chooser, crossterm::event::KeyCode::Down, 5);
        draw_chooser(100, 9, &mut chooser, &Styles::new(false));
        press_chooser(&mut chooser, crossterm::event::KeyCode::Up, 1);
        let before = draw_chooser(100, 9, &mut chooser, &Styles::new(false));
        let items = chooser.items().to_vec();
        let mut chooser = chooser.rebuilt(items);
        let after = draw_chooser(100, 9, &mut chooser, &Styles::new(false));
        assert_eq!(screen(&before), screen(&after));
        assert_bracketed(&after, "5 out5", true, false);
        assert!(screen(&after).contains("6 out6"), "{}", screen(&after));
    }

    #[test]
    fn markers_keep_their_own_role_colour_inside_the_selected_row() {
        let mut chooser = review_chooser();
        let buffer = draw_chooser(100, 16, &mut chooser, &Styles::new(false));
        let selected = row_of(&buffer, "revise");
        let width = usize::from(buffer.area.width);
        let colour_of = |symbol: &str| {
            buffer.content()[selected * width..(selected + 1) * width]
                .iter()
                .find(|cell| cell.symbol() == symbol)
                .map(|cell| cell.fg)
        };
        assert_eq!(colour_of("◆"), Some(Color::Indexed(130)));
        assert_eq!(colour_of("↩"), Some(Color::Reset));
        let reject = row_of(&buffer, "3 reject");
        let bang = column_in(&buffer, reject, "!");
        assert_eq!(
            cell_at(&buffer, bang, u16::try_from(reject).unwrap()).1,
            Color::Red
        );
    }
}

mod shortcut_bar_and_help {
    use super::*;

    fn line_text(line: &ratatui::text::Line) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    #[test]
    fn the_bar_names_the_help_key_esc_menu_on_root_lists_and_a_form_has_none() {
        let styles = Styles::new(false);
        for (context, expected, keys) in [
            (Context::List, "Esc menu  ? help", 2),
            (Context::History, "Esc menu  ? help", 2),
            (Context::Repositories, "Esc menu  ? help", 2),
            (Context::Queues, "Esc menu  ? help", 2),
            (Context::Details, "? help", 1),
            (Context::Panel, "? help", 1),
        ] {
            let line = keymap::hint_line(context, &styles, 120);
            assert_eq!(line_text(&line).trim(), expected, "{context:?}");
            let caps = line
                .spans
                .iter()
                .filter(|span| span.style == styles.key_cap())
                .count();
            assert_eq!(caps, keys, "each key sits on a cap");
        }
        // `?` is text in a form, so the bar does not promise it there.
        let form = keymap::hint_line(Context::Form, &styles, 120);
        assert_eq!(line_text(&form).trim(), "");
    }

    #[test]
    fn help_hides_a_section_that_has_no_keys_and_wraps_in_a_narrow_area() {
        let content = keymap::help_content(Context::HistoryDetails, None, false, true);
        assert!(
            content
                .here
                .iter()
                .all(|section| section.section != keymap::Section::Actions),
            "the premise: the history details have no action key"
        );
        let buffer = draw(100, 40, |frame| {
            narsor::tui::help_window::render(
                frame,
                frame.area(),
                "History: details",
                &content,
                0,
                &Styles::new(false),
            );
        });
        let shown = screen(&buffer);
        assert!(shown.contains("History: details — navigation"), "{shown}");
        assert!(!shown.contains("— actions"), "{shown}");

        let panel = keymap::help_content(Context::Panel, None, false, true);
        let buffer = draw(30, 200, |frame| {
            narsor::tui::help_window::render(
                frame,
                frame.area(),
                "Answer panel",
                &panel,
                0,
                &Styles::new(false),
            );
        });
        let words: String = screen(&buffer)
            .split_whitespace()
            .filter(|word| *word != "│")
            .collect::<Vec<_>>()
            .join(" ");
        assert!(words.contains("the terminal must report Shift"), "{words}");

        // No room for a line: the border only, nothing to scroll.
        draw(30, 2, |frame| {
            let view = narsor::tui::help_window::render(
                frame,
                frame.area(),
                "Answer panel",
                &panel,
                5,
                &Styles::new(false),
            );
            assert_eq!((view.visible, view.max_scroll), (0, 0));
        });
    }

    #[test]
    fn a_bar_too_narrow_for_the_hint_shows_nothing_of_it() {
        let narrow = keymap::hint_line(Context::List, &Styles::new(true), 4);
        assert_eq!(line_text(&narrow), "");
    }
}

mod connection_render {
    use super::*;

    fn header(connection: &Connection, now: Instant, styles: &Styles) -> (String, Buffer) {
        let buffer = draw(40, 1, |frame| {
            frame.render_widget(
                Paragraph::new(ratatui::text::Line::from(
                    connection.status(now).span(styles),
                )),
                Rect::new(0, 0, 40, 1),
            )
        });
        (rows(&buffer)[0].trim_end().to_string(), buffer)
    }

    #[test]
    fn each_state_has_icon_and_words_and_its_role_colour() {
        let styles = Styles::new(false);
        let start = Instant::now();
        let mut connection = Connection::new("local");
        connection.on_data(start);
        let (text, buffer) = header(&connection, start, &styles);
        assert_eq!(text, "● live");
        assert_eq!(buffer.content()[0].fg, Color::Green);

        connection.on_failure(start, Some(Duration::from_secs(12)));
        let (text, buffer) = header(&connection, start, &styles);
        assert_eq!(text, "◌ retrying (12s)");
        assert_eq!(buffer.content()[0].fg, Color::Yellow);

        connection.on_failure(start, None);
        let (text, buffer) = header(&connection, start, &styles);
        assert_eq!(text, "✖ no connection");
        assert_eq!(buffer.content()[0].fg, Color::Red);
    }

    #[test]
    fn without_colour_the_words_and_icons_still_tell_the_states_apart() {
        let styles = Styles::new(true);
        let start = Instant::now();
        let mut connection = Connection::new("local");
        connection.on_data(start);
        let live = header(&connection, start, &styles).0;
        connection.on_failure(start, None);
        let down = header(&connection, start, &styles).0;
        assert_ne!(live, down);
        assert!(down.starts_with('✖') && live.starts_with('●'));
    }
}

/// R17: views name roles, not colours. The whole of `src/tui` is checked —
/// the directory is listed, so a new file is covered the day it appears.
mod colour_discipline {
    use super::*;

    /// The one module that may name a colour.
    const ROLE_MODULE: &str = "style.rs";

    fn tui_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/tui")
    }

    /// Lines of `sources` that name a colour, as `file:line: text`.
    fn colour_references(directory: &std::path::Path, sources: &[String]) -> Vec<String> {
        let mut found = Vec::new();
        for source in sources
            .iter()
            .filter(|source| source.as_str() != ROLE_MODULE)
        {
            let text = fs::read_to_string(directory.join(source))
                .unwrap_or_else(|error| panic!("{source}: {error}"));
            for (number, line) in text.lines().enumerate() {
                // `Color::Reset` hands a cell back to the terminal's own
                // colours: it names no colour.
                if line.replace("Color::Reset", "").contains("Color::") {
                    found.push(format!("{source}:{}: {}", number + 1, line.trim()));
                }
            }
        }
        found
    }

    /// Every `.rs` file under `directory`, relative to it, sorted.
    fn rust_sources(directory: &std::path::Path) -> Vec<String> {
        fn walk(directory: &std::path::Path, prefix: &str, found: &mut Vec<String>) {
            for entry in fs::read_dir(directory).expect("list the directory") {
                let entry = entry.expect("a directory entry");
                let name = entry.file_name().to_string_lossy().into_owned();
                let relative = if prefix.is_empty() {
                    name.clone()
                } else {
                    format!("{prefix}/{name}")
                };
                if entry.path().is_dir() {
                    walk(&entry.path(), &relative, found);
                } else if name.ends_with(".rs") {
                    found.push(relative);
                }
            }
        }
        let mut found = Vec::new();
        walk(directory, "", &mut found);
        found.sort();
        found
    }

    #[test]
    fn nothing_in_the_tui_names_a_colour_outside_the_role_module() {
        let sources = rust_sources(&tui_dir());
        for expected in [
            "transcript.rs",
            "conversation.rs",
            "scroll.rs",
            "task_app/mod.rs",
            "task_app/tabs/info.rs",
        ] {
            assert!(
                sources.iter().any(|source| source == expected),
                "the listing must reach {expected}: {sources:?}"
            );
        }
        assert_eq!(
            colour_references(&tui_dir(), &sources),
            Vec::<String>::new()
        );
    }

    #[test]
    fn the_scan_finds_a_colour_when_one_is_there_and_skips_the_role_module() {
        let directory =
            std::env::temp_dir().join(format!("narsor-colour-scan-{}", std::process::id()));
        fs::create_dir_all(&directory).expect("a scratch directory");
        fs::write(
            directory.join("view.rs"),
            "let x = Color::Red;\ncell.bg = Color::Reset;\n",
        )
        .expect("write");
        fs::write(directory.join("style.rs"), "let y = Color::Green;\n").expect("write");
        let sources = vec!["view.rs".to_string(), "style.rs".to_string()];
        let found = colour_references(&directory, &sources);
        let _ = fs::remove_dir_all(&directory);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].starts_with("view.rs:1:"));
    }

    /// Text stays in the 16 ANSI colours, so it inherits the terminal theme.
    /// A colour outside them — RGB or one of the 256 — only ever fills a
    /// background: the task header, the answer panel, the selected row.
    #[test]
    fn the_role_module_is_where_the_colours_are() {
        let style = fs::read_to_string(tui_dir().join(ROLE_MODULE)).expect("style.rs");
        assert!(style.contains("Color::Cyan"));
        for line in style
            .lines()
            .filter(|line| line.contains("Color::Rgb") || line.contains("Color::Indexed"))
            .filter(|line| !line.contains("CONDUCTOR_BROWN"))
            // The one exception: the text of a pill on the frame is true black.
            .filter(|line| !line.contains("fg(Color::Rgb(0, 0, 0)).bg(ground)"))
        {
            assert!(
                line.contains(".bg(") && !line.contains(".fg("),
                "only the 16 ANSI colours for text: {}",
                line.trim()
            );
        }
    }
}

/// U8: the task application's screens — the wide and the narrow layout, the
/// request for room and the connection states.
mod task_app_render {
    use super::*;

    use chrono::{Duration as ChronoDuration, TimeZone, Utc};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use narsor::api::{ApiClient, ClientError};
    use narsor::tui::task_app::{layout, TaskApp};
    use narsor_engine::domain::ExecutionStatus;
    use narsor_engine::orchestration::AttentionKind;

    use crate::task_app_support::{
        listing, queued, titled, waiting, waiting_for_capacity, with_controller, with_runner,
    };

    fn app() -> TaskApp {
        let client = ApiClient::new("127.0.0.1:9".parse().unwrap(), "token");
        TaskApp::new(client, "local", None)
    }

    fn press(app: &mut TaskApp, code: KeyCode) {
        app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
    }

    /// The screen of the origin's mock-up: a running task, one that waits for
    /// an approval, a failed one, two queued, a finished one.
    fn busy_app() -> TaskApp {
        let mut app = app();
        let controlled = |id: &str, runner_state: &str, rank| {
            with_controller(crate::task_app_support::task(id, runner_state, rank))
        };
        app.load(listing(
            vec![
                titled(
                    with_runner(
                        controlled("a", "running", 1),
                        ExecutionStatus::Running,
                        "edit",
                    ),
                    "NAR-14",
                ),
                titled(
                    waiting(
                        with_runner(
                            controlled("b", "running", 2),
                            ExecutionStatus::Running,
                            "approval",
                        ),
                        AttentionKind::Approval,
                    ),
                    "NAR-12",
                ),
                titled(
                    waiting(controlled("c", "unknown", 3), AttentionKind::Problem),
                    "NAR-9",
                ),
                titled(waiting_for_capacity(queued("d", 4), 1, 2, 3), "NAR-16"),
                titled(waiting_for_capacity(queued("e", 5), 2, 2, 3), "NAR-17"),
                titled(
                    with_runner(
                        controlled("f", "running", 6),
                        ExecutionStatus::Completed,
                        "done",
                    ),
                    "NAR-8",
                ),
            ],
            "c",
        ));
        app
    }

    /// The first screen row of the task whose list column holds `needle`.
    fn list_row(buffer: &Buffer, needle: &str) -> usize {
        let rows = rows(buffer);
        let found = rows
            .iter()
            .position(|row| {
                row.chars()
                    .take(usize::from(layout::LIST_WIDTH))
                    .collect::<String>()
                    .contains(needle)
            })
            .unwrap_or_else(|| panic!("{needle:?} is not in the list:\n{}", screen(buffer)));
        let marker_line = |row: &str| {
            let content: String = row.chars().skip(3).take(5).collect();
            [
                "○", "◷", "⊘", "⟳", "●", "↺", "?", "!", "◑", "‖", "✓", "▪", "·", "↻",
            ]
            .iter()
            .any(|icon| content.starts_with(&format!("{icon}  ")))
        };
        if found > 0 && !marker_line(&rows[found]) && marker_line(&rows[found - 1]) {
            found - 1
        } else {
            found
        }
    }

    fn render(width: u16, height: u16, app: &mut TaskApp, styles: &Styles) -> Buffer {
        draw(width, height, |frame| {
            layout::render(frame, app, styles, Instant::now())
        })
    }

    #[test]
    fn the_wide_screen_has_the_header_the_list_and_the_details() {
        let mut app = busy_app();
        let buffer = render(120, 30, &mut app, &Styles::new(false));
        let screen = screen(&buffer);

        let header = &rows(&buffer)[0];
        for expected in ["narsor · local", "● live", "slots 2/3", "? 1", "! 1"] {
            assert!(header.contains(expected), "{expected:?} in {header:?}");
        }
        assert!(rows(&buffer)[1].contains("Tasks"));
        assert!(
            rows(&buffer)[1].contains("NAR-14"),
            "the details name the selected task"
        );

        let list_rows: Vec<String> = rows(&buffer)
            .iter()
            .map(|row| row.chars().skip(3).take(25).collect::<String>())
            .collect();
        let find = |needle: &str| list_row(&buffer, needle);
        assert!(
            list_rows[find("NAR-14")].starts_with("●  id:a"),
            "{:?}",
            list_rows[find("NAR-14")]
        );
        assert!(list_rows[find("NAR-12")].starts_with("?  id:b"));
        assert!(list_rows[find("NAR-9 ")].starts_with("!  id:c"));
        assert!(list_rows[find("NAR-16")].starts_with("◷  id:d"));
        // The row order is the queue; a queued row shows no place of its own.
        assert!(!list_rows[find("NAR-16") + 2].contains('#'));
        assert!(list_rows[find("NAR-8 ")].starts_with("✓  id:f"));
        assert!(list_rows[find("NAR-12") + 2].contains("approval"));
        assert!(
            find("NAR-14") < find("NAR-12")
                && find("NAR-12") < find("NAR-9 ")
                && find("NAR-17") < find("NAR-8 "),
            "the rows are in the server's order"
        );

        let bar = rows(&buffer).last().cloned().unwrap();
        assert_eq!(
            bar.trim(),
            "Esc menu  ? help",
            "the bar names the menu and help"
        );
        assert!(
            screen.contains("Progress") && screen.contains("Events"),
            "the details have their tabs:\n{screen}"
        );
    }

    #[test]
    fn the_list_column_is_28_wide_and_the_details_begin_right_after() {
        let mut app = busy_app();
        let buffer = render(120, 30, &mut app, &Styles::new(true));
        let top = &rows(&buffer)[1];
        let corners: Vec<(usize, char)> = top
            .chars()
            .enumerate()
            .filter(|(_, c)| "╭╮".contains(*c))
            .collect();
        let list = usize::from(layout::LIST_WIDTH);
        assert_eq!(
            corners,
            vec![(0, '╭'), (list - 1, '╮'), (list, '╭'), (119, '╮')],
            "{top:?}"
        );
    }

    /// AE1: the panel with the keys has a thick frame in the focus colour,
    /// the other a thin grey one; `Enter` hands the focus over.
    #[test]
    fn the_focused_panel_has_a_thick_cyan_frame_and_the_other_a_thin_grey_one() {
        let mut app = busy_app();
        let list_right = layout::LIST_WIDTH - 1;
        let detail_left = layout::LIST_WIDTH;
        let buffer = render(120, 30, &mut app, &Styles::new(false));
        assert_frame(&buffer, 0, list_right, ROUNDED, Color::Cyan);
        assert_frame(&buffer, detail_left, 119, ROUNDED, Color::DarkGray);
        assert_eq!(cell_at(&buffer, 0, 15), ("│".to_string(), Color::Cyan));
        assert_eq!(
            cell_at(&buffer, 119, 15),
            ("│".to_string(), Color::DarkGray)
        );

        press(&mut app, KeyCode::Enter);
        let buffer = render(120, 30, &mut app, &Styles::new(false));
        assert_frame(&buffer, 0, list_right, ROUNDED, Color::DarkGray);
        assert_frame(&buffer, detail_left, 119, ROUNDED, Color::Cyan);
        let title = column_of(&buffer, 1, detail_left, "N").unwrap();
        assert_eq!(buffer[(title, 1)].bg, Color::Cyan);
        assert!(bold_at(&buffer, title, 1));
        assert_eq!(cell_at(&buffer, 2, 1), ("T".to_string(), Color::DarkGray));
        assert!(!bold_at(&buffer, 2, 1));
    }

    /// AE2 without colour: the `▸` marker and the bold title tell the panels
    /// apart.
    #[test]
    fn without_colour_the_focused_panel_has_a_marker_and_a_bold_title() {
        let mut app = busy_app();
        let buffer = render(120, 30, &mut app, &Styles::new(true));
        let list_right = layout::LIST_WIDTH - 1;
        assert_frame(&buffer, 0, list_right, ROUNDED, Color::Reset);
        assert_frame(&buffer, layout::LIST_WIDTH, 119, ROUNDED, Color::Reset);
        assert_eq!(cell_at(&buffer, 1, 1).0, "▸", "{}", rows(&buffer)[1]);
        assert_eq!(cell_at(&buffer, 2, 1).0, " ", "{}", rows(&buffer)[1]);
        assert!(bold_at(&buffer, 1, 1), "the active title is bold");
        let title = column_of(&buffer, 1, layout::LIST_WIDTH, "N").unwrap();
        assert!(!bold_at(&buffer, title, 1), "the other title is not");
        assert!(
            !rows(&buffer)[1]
                .chars()
                .skip(layout::LIST_WIDTH as usize)
                .any(|c| c == '▸'),
            "the other panel has no marker"
        );
        assert!(buffer
            .content()
            .iter()
            .all(|cell| cell.fg == Color::Reset && cell.bg == Color::Reset));
    }

    #[test]
    fn the_header_is_the_first_row_with_no_frame_around_the_screen() {
        let mut app = busy_app();
        for width in [60, 80, 120] {
            let buffer = render(width, 24, &mut app, &Styles::new(false));
            let header = &rows(&buffer)[0];
            assert!(header.contains("narsor"), "{width}: {header:?}");
            assert!(header.contains("? 1 · ! 1"), "{width}: {header:?}");
            assert!(
                !header.contains(['╭', '╮', '╰', '╯', '│', '─']),
                "{width}: {header:?}"
            );
        }
    }

    /// R5: in the narrow layout the one panel shown has the focus frame.
    #[test]
    fn at_80_columns_the_one_panel_shown_has_the_thick_frame() {
        let mut app = busy_app();
        let buffer = render(80, 24, &mut app, &Styles::new(false));
        assert!(rows(&buffer)[1].contains("Tasks"));
        assert_frame(&buffer, 0, 79, ROUNDED, Color::Cyan);

        press(&mut app, KeyCode::Enter);
        let buffer = render(80, 24, &mut app, &Styles::new(false));
        assert!(screen(&buffer).contains("Progress"));
        assert_frame(&buffer, 0, 79, ROUNDED, Color::Cyan);
    }

    #[test]
    fn at_60x20_the_screen_and_the_help_fit() {
        let mut app = busy_app();
        let buffer = render(60, 20, &mut app, &Styles::new(false));
        assert!(rows(&buffer)[0].contains("narsor"));
        assert_frame(&buffer, 0, 59, ROUNDED, Color::Cyan);
        press(&mut app, KeyCode::Char('?'));
        let buffer = render(60, 20, &mut app, &Styles::new(false));
        let help = row_of(&buffer, "Help");
        assert!(help >= 1, "the help leaves the header alone");
        let bar = rows(&buffer).last().cloned().unwrap();
        assert!(!bar.contains("Help"), "{bar}");
    }

    /// AE1: the help window and the other views draw no square or thick
    /// corner or edge any more.
    #[test]
    fn no_view_draws_a_square_or_thick_frame() {
        const OLD: [char; 9] = ['┌', '┐', '└', '┘', '┏', '┓', '┗', '┛', '┃'];
        let mut app = busy_app();
        for no_color in [false, true] {
            let buffer = render(120, 30, &mut app, &Styles::new(no_color));
            assert!(!screen(&buffer).contains(OLD), "{}", screen(&buffer));
            press(&mut app, KeyCode::Enter);
            let buffer = render(120, 30, &mut app, &Styles::new(no_color));
            assert!(!screen(&buffer).contains(OLD), "{}", screen(&buffer));
            press(&mut app, KeyCode::Esc);
        }
        press(&mut app, KeyCode::Char('?'));
        let buffer = render(120, 30, &mut app, &Styles::new(false));
        let help = row_of(&buffer, "Help");
        assert!(rows(&buffer)[help].contains('╭'), "{}", screen(&buffer));
        assert!(!screen(&buffer).contains(OLD), "{}", screen(&buffer));
        let mut chooser = review_chooser();
        let buffer = draw_chooser(80, 24, &mut chooser, &Styles::new(false));
        assert!(!screen(&buffer).contains(OLD), "{}", screen(&buffer));
        assert!(screen(&buffer).contains('╭'));
    }

    #[test]
    fn at_90_columns_the_list_is_full_screen_and_enter_swaps_it_for_the_details() {
        let mut app = busy_app();
        let list = render(90, 30, &mut app, &Styles::new(false));
        assert!(screen(&list).contains("NAR-17"));
        assert!(!screen(&list).contains("Progress"));
        assert!(screen(&list).contains("Tasks"));

        press(&mut app, KeyCode::Enter);
        let details = render(90, 30, &mut app, &Styles::new(false));
        assert!(screen(&details).contains("Progress"));
        assert!(!screen(&details).contains("NAR-17"));
        let bar = rows(&render(90, 30, &mut app, &Styles::new(false)))
            .last()
            .cloned()
            .unwrap();
        assert_eq!(bar.trim(), "? help");
    }

    #[test]
    fn a_small_terminal_only_asks_for_more_room() {
        let mut app = busy_app();
        let buffer = render(50, 15, &mut app, &Styles::new(false));
        let screen = screen(&buffer);
        assert!(screen.contains("enlarge the window"), "{screen}");
        assert!(screen.contains("50×15"));
        assert!(!screen.contains("NAR-14"));
    }

    #[test]
    fn without_a_connection_the_rows_are_grey_with_their_age_and_the_header_says_so() {
        let mut app = busy_app();
        app.on_stream(Some(Err(ClientError::Unavailable("reset".into()))));
        let buffer = render(120, 30, &mut app, &Styles::new(false));
        let header = &rows(&buffer)[0];
        assert!(header.contains("◌ retrying ("), "{header:?}");
        assert!(header.contains("data from"), "{header:?}");

        let row = list_row(&buffer, "NAR-14");
        let width = usize::from(buffer.area.width);
        let cells = &buffer.content()[row * width..(row + 1) * width];
        let title_cells = &buffer.content()[(row + 1) * width..(row + 2) * width];
        let title_cell = title_cells
            .iter()
            .find(|cell| cell.symbol() == "N")
            .unwrap();
        assert_eq!(title_cell.fg, Color::DarkGray, "stale data is grey");
        let marker = cells.iter().find(|cell| cell.symbol() == "●").unwrap();
        assert_eq!(marker.fg, Color::DarkGray);
    }

    #[test]
    fn a_connecting_screen_says_which_server_and_has_no_rows() {
        let mut app = app();
        let buffer = render(100, 24, &mut app, &Styles::new(false));
        assert!(
            rows(&buffer)[0].contains("◌ connecting to local"),
            "{:?}",
            rows(&buffer)[0]
        );
        assert!(screen(&buffer).contains("no data"));
    }

    /// AE1: the selected task has a cyan bar beside all lines while the list has the focus,
    /// and its markers keep their colours (R13).
    #[test]
    fn live_markers_keep_their_colours_inside_the_barred_selection() {
        let mut app = busy_app();
        press(&mut app, KeyCode::Down);
        let buffer = render(120, 30, &mut app, &Styles::new(false));
        let row = list_row(&buffer, "NAR-12");
        let y = row as u16;
        assert_eq!(
            cell_at(&buffer, 3, y),
            ("?".to_string(), Color::Yellow),
            "the icon keeps its role colour"
        );
        assert_task_bar(&buffer, row, marks(true, false));
        let other = list_row(&buffer, "NAR-14");
        assert_eq!(bar(&buffer, other).0, " ");
        assert_eq!(bar(&buffer, other + 1).0, " ");
        assert_eq!(bar(&buffer, other + 2).0, " ");
        assert!(no_reversed_in_list(&buffer), "{}", screen(&buffer));
    }

    /// AE1: a task whose work ended holds no slot: the header counts only the
    /// slot of the running one, and the row says so next to its state.
    #[test]
    fn a_finished_task_without_a_slot_is_marked_and_not_counted() {
        use crate::task_app_support::{task, without_slot};
        let mut app = app();
        let finished = without_slot(titled(
            with_runner(
                with_controller(task("a", "running", 1)),
                ExecutionStatus::Completed,
                "done",
            ),
            "NAR-1",
        ));
        let running = titled(
            with_runner(
                with_controller(task("b", "running", 2)),
                ExecutionStatus::Running,
                "edit",
            ),
            "NAR-2",
        );
        app.load(listing(vec![finished, running], "c"));
        let buffer = render(120, 30, &mut app, &Styles::new(false));
        let header = &rows(&buffer)[0];
        assert!(header.contains("slots 1 "), "{header:?}");
        let list_rows: Vec<String> = rows(&buffer)
            .iter()
            .map(|row| row.chars().skip(3).take(25).collect::<String>())
            .collect();
        let at = list_row(&buffer, "NAR-1");
        assert!(list_rows[at].starts_with("✓  id:a"), "{:?}", list_rows[at]);
        assert!(
            list_rows[at + 2].trim_end_matches(['│', ' ']).is_empty(),
            "a finished task has no third line: {:?}",
            list_rows[at + 2]
        );
        let at = list_row(&buffer, "NAR-2");
        assert!(list_rows[at].starts_with("●  id:b"), "{:?}", list_rows[at]);
        assert!(!list_rows[at + 2].contains("no slot"));
    }

    /// Every state has its own icon; the rows keep their order.
    #[test]
    fn every_task_state_has_an_icon() {
        use crate::task_app_support::task;
        use narsor_engine::orchestration::TaskState;
        let cases = [
            (TaskState::Queued, "◷"),
            (TaskState::Running, "●"),
            (TaskState::HumanNeeded, "?"),
            (TaskState::Paused, "‖"),
            (TaskState::Finished, "✓"),
            (TaskState::Error, "!"),
            (TaskState::Archived, "▪"),
            (TaskState::Unrecognized, "·"),
        ];
        let mut app = app();
        let tasks = cases
            .iter()
            .enumerate()
            .map(|(index, (state, _))| {
                let mut one = titled(
                    with_controller(task(&format!("t{index}"), "running", index as u32 + 1)),
                    &format!("TASK-{index}"),
                );
                one.state = *state;
                one.holds_slot = true;
                one
            })
            .collect();
        app.load(listing(tasks, "c"));
        let buffer = render(120, 40, &mut app, &Styles::new(false));
        let mut last = 0;
        for (index, (state, glyph)) in cases.iter().enumerate() {
            let at = list_row(&buffer, &format!("TASK-{index}"));
            let list_rows: Vec<String> = rows(&buffer)
                .iter()
                .map(|row| row.chars().skip(3).take(25).collect::<String>())
                .collect();
            assert!(
                list_rows[at].contains(glyph),
                "{state:?}: {:?}",
                list_rows[at]
            );
            assert!(at >= last, "the rows keep their order");
            last = at;
        }
    }

    /// A summary from a control plane that sends no state is drawn with the
    /// neutral icon, and nothing panics.
    #[test]
    fn a_summary_without_a_state_is_drawn_neutral() {
        use crate::task_app_support::task;
        let mut value =
            serde_json::to_value(titled(task("a", "running", 1), "NAR-1")).expect("a summary");
        let object = value.as_object_mut().unwrap();
        object.remove("state");
        object.remove("holds_slot");
        let old: narsor_engine::controller_protocol::TaskSummary =
            serde_json::from_value(value).expect("a summary of an older control plane");
        let mut app = app();
        app.load(listing(vec![old], "c"));
        let buffer = render(120, 30, &mut app, &Styles::new(false));
        let text = screen(&buffer);
        assert!(text.contains("·  id:a"), "{text}");
    }

    /// AE5: a selected task with a problem keeps its red markers, and no cell
    /// of the list is reversed.
    #[test]
    fn a_selected_problem_keeps_its_red_markers() {
        let mut app = busy_app();
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        let buffer = render(120, 30, &mut app, &Styles::new(false));
        let row = list_row(&buffer, "NAR-9 ");
        let y = row as u16;
        assert_eq!(cell_at(&buffer, 3, y), ("!".to_string(), Color::Red));
        assert_task_bar(&buffer, row, marks(true, false));
        assert!(no_reversed_in_list(&buffer), "{}", screen(&buffer));
    }

    /// AE1: with the focus gone to the details the bar stays where it
    /// was, grey, and no task moves.
    #[test]
    fn enter_greys_the_bar_and_moves_no_row() {
        let mut app = busy_app();
        press(&mut app, KeyCode::Down);
        let titles = ["NAR-14", "NAR-12", "NAR-9 ", "NAR-16", "NAR-17", "NAR-8 "];
        let before = render(120, 30, &mut app, &Styles::new(false));
        let rows_before: Vec<usize> = titles.iter().map(|t| list_row(&before, t)).collect();

        press(&mut app, KeyCode::Enter);
        let after = render(120, 30, &mut app, &Styles::new(false));
        let rows_after: Vec<usize> = titles.iter().map(|t| list_row(&after, t)).collect();
        assert_eq!(rows_before, rows_after, "{}", screen(&after));
        let row = list_row(&after, "NAR-12");
        assert_task_bar(&after, row, marks(false, false));
    }

    /// AE1: without colour the weight of the bar tells the
    /// focus apart.
    #[test]
    fn without_colour_every_marker_and_the_bar_survives() {
        let mut app = busy_app();
        press(&mut app, KeyCode::Down);
        let buffer = render(120, 30, &mut app, &Styles::new(true));
        let screen = screen(&buffer);
        for marker in ["?  id:", "!  id:", "◷", "✓", "● live", "? 1", "! 1"] {
            assert!(screen.contains(marker), "{marker:?} lost:\n{screen}");
        }
        assert!(
            buffer
                .content()
                .iter()
                .all(|cell| cell.fg == Color::Reset && cell.bg == Color::Reset),
            "NO_COLOR draws no colour at all"
        );
        let row = list_row(&buffer, "NAR-12");
        assert_task_bar(&buffer, row, marks(true, true));
        let y = row as u16;
        assert!(bold_at(&buffer, 1, y) && bold_at(&buffer, 1, y + 1));
        assert!(no_reversed_in_list(&buffer));

        press(&mut app, KeyCode::Enter);
        let buffer = render(120, 30, &mut app, &Styles::new(true));
        let row = list_row(&buffer, "NAR-12");
        assert_task_bar(&buffer, row, marks(false, true));
        let y = row as u16;
        let dim = |x: u16, y: u16| buffer[(x, y)].modifier.contains(Modifier::DIM);
        assert!(dim(1, y) && dim(1, y + 1));
        assert!(!bold_at(&buffer, 1, y));
        assert!(no_reversed_in_list(&buffer));
    }

    #[test]
    fn the_help_is_a_centered_window_with_the_place_sections_and_the_global_keys() {
        let mut app = busy_app();
        press(&mut app, KeyCode::Char('?'));
        let buffer = render(120, 40, &mut app, &Styles::new(false));
        let screen = screen(&buffer);
        let rows = rows(&buffer);
        let row_with = |text: &str| {
            rows.iter()
                .position(|row| row.contains(text))
                .unwrap_or_else(|| panic!("no `{text}`:\n{screen}"))
        };
        let (navigation, actions, everywhere) = (
            row_with("Task list — navigation"),
            row_with("Task list — actions"),
            row_with("── everywhere "),
        );
        assert!(navigation < actions && actions < everywhere, "{screen}");
        assert!(rows[everywhere + 1].contains("? help"), "{screen}");

        // Centered and narrower than the screen: the list shows around it.
        let top = rows.iter().position(|row| row.contains("Help")).unwrap();
        let left = rows[top]
            .chars()
            .position(|c| c == '╭' || c == '┌')
            .unwrap();
        let right = rows[top].chars().count()
            - 1
            - rows[top]
                .chars()
                .rev()
                .position(|c| c == '╮' || c == '┐')
                .unwrap();
        assert!(right - left + 1 < 120, "{screen}");
        assert!(left.abs_diff(119 - right) <= 1, "not centered:\n{screen}");
        assert!(screen.contains("NAR-"), "the list is hidden:\n{screen}");

        // R11: the keys end in one column, the descriptions start in one.
        let column = |text: &str| {
            let row = &rows[row_with(text)];
            row[..row.find(text).unwrap()].chars().count()
        };
        assert_eq!(
            column("select the next task that waits for you"),
            column("hide or show finished tasks")
        );
        press(&mut app, KeyCode::Char('x'));
        assert!(!app.is_help_open(), "any other key closes it");
    }

    /// AE6, R12, R13: a help taller than the screen scrolls and says there
    /// is more; any other key closes it, and it opens at the top again.
    #[test]
    fn a_help_taller_than_the_screen_scrolls_and_marks_what_is_hidden() {
        let mut app = busy_app();
        press(&mut app, KeyCode::Char('?'));
        let shown = |app: &mut TaskApp| screen(&render(120, 20, app, &Styles::new(false)));
        let first = shown(&mut app);
        assert!(
            first.contains("▼ more") && !first.contains("▲ more"),
            "{first}"
        );
        let mut last = first.clone();
        for _ in 0..40 {
            press(&mut app, KeyCode::Down);
            last = shown(&mut app);
        }
        assert!(app.is_help_open(), "scrolling keeps the help");
        assert!(
            last.contains("▲ more") && !last.contains("▼ more"),
            "{last}"
        );
        press(&mut app, KeyCode::PageUp);
        press(&mut app, KeyCode::PageUp);
        assert!(shown(&mut app).contains("▼ more"));
        press(&mut app, KeyCode::Char('x'));
        assert!(!app.is_help_open());
        press(&mut app, KeyCode::Char('?'));
        let again = shown(&mut app);
        assert!(!again.contains("▲ more"), "it opens at the top:\n{again}");
    }

    #[test]
    fn the_help_is_drawn_on_a_screen_too_small_for_the_interface() {
        let mut app = busy_app();
        press(&mut app, KeyCode::Char('?'));
        let small = screen(&render(50, 12, &mut app, &Styles::new(false)));
        assert!(small.contains("Help"), "{small}");
    }

    #[test]
    fn the_notification_sits_on_the_bar() {
        let mut app = busy_app();
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Char('+'));
        press(&mut app, KeyCode::Char('+'));
        press(&mut app, KeyCode::Char('+'));
        press(&mut app, KeyCode::End);
        press(&mut app, KeyCode::Char('+'));
        let buffer = render(120, 30, &mut app, &Styles::new(false));
        // NAR-8 is finished, so it cannot be moved.
        assert!(
            rows(&buffer)
                .iter()
                .any(|row| row.contains("move: the task is not queued")),
            "{}",
            screen(&buffer)
        );
        // The notification takes the place of `? help`, on the left, and gives
        // it back when it ends.
        let bar = rows(&buffer).last().cloned().unwrap();
        assert!(bar.starts_with("! move: the task is not queued"), "{bar}");
        assert!(!bar.contains('?'), "{bar}");
        let later = draw(120, 30, |frame| {
            layout::render(
                frame,
                &mut app,
                &Styles::new(false),
                Instant::now() + std::time::Duration::from_secs(7),
            )
        });
        assert_eq!(rows(&later).last().unwrap().trim(), "Esc menu  ? help");
    }

    #[test]
    fn a_long_task_title_is_cut_on_the_second_line_of_a_three_line_row() {
        let mut app = app();
        let mut long = titled(
            with_runner(
                with_controller(crate::task_app_support::task("a", "running", 1)),
                ExecutionStatus::Running,
                "review",
            ),
            "Krótki opis",
        );
        long.title = Some("Bardzo długi tytuł zadania który nie mieści się w kolumnie".into());
        app.load(listing(vec![long], "c"));
        let buffer = render(120, 30, &mut app, &Styles::new(true));
        let row = list_row(&buffer, "Bardzo");
        assert!(
            content_text(&buffer, row).starts_with("●  id:a"),
            "{}",
            screen(&buffer)
        );
        assert!(
            content_text(&buffer, row + 1).starts_with("   Bardzo długi tytuł …"),
            "{:?}",
            content_text(&buffer, row + 1)
        );
        assert!(
            content_text(&buffer, row + 2).starts_with("   review"),
            "{:?}",
            content_text(&buffer, row + 2)
        );
    }

    #[test]
    fn a_long_title_is_cut_with_an_ellipsis_and_the_label_goes_under_it() {
        let mut app = app();
        let title = "Bardzo długi tytuł zadania który nie mieści się w kolumnie";
        let long = titled(
            with_runner(
                with_controller(crate::task_app_support::task("a", "running", 1)),
                ExecutionStatus::Running,
                "a long implementation label that fills the row",
            ),
            title,
        );
        app.load(listing(vec![long], "c"));
        let buffer = render(120, 30, &mut app, &Styles::new(true));
        let row = list_row(&buffer, "Bardzo");
        // The list's inside is 26 columns: 2 for the bar prefix, 3 for the
        // icon, and 1 reserved at the right edge. The title has 18 cells.
        assert!(
            content_text(&buffer, row).starts_with("●  id:a"),
            "{}",
            screen(&buffer)
        );
        assert!(
            content_text(&buffer, row + 1).starts_with("   Bardzo długi tytuł …"),
            "{:?}",
            content_text(&buffer, row + 1)
        );
        assert!(
            content_text(&buffer, row + 2).starts_with("   a long"),
            "{:?}",
            content_text(&buffer, row + 2)
        );
        let right_edge = layout::LIST_WIDTH - 2;
        assert_eq!(buffer[(right_edge, row as u16)].symbol(), " ");
        assert_eq!(buffer[(right_edge, (row + 1) as u16)].symbol(), " ");
        assert!(!list_text(&buffer, row + 1).contains("mieści"));
        assert!(!list_text(&buffer, row + 2).contains("mieści"));
    }

    /// The cells of the list column (inside its frame) of screen row `row`.
    fn list_cells(buffer: &Buffer, row: usize) -> &[ratatui::buffer::Cell] {
        let width = usize::from(buffer.area.width);
        &buffer.content()[row * width + 1..row * width + usize::from(layout::LIST_WIDTH) - 1]
    }

    fn list_text(buffer: &Buffer, row: usize) -> String {
        list_cells(buffer, row)
            .iter()
            .map(|cell| cell.symbol())
            .collect()
    }

    /// What a row of the list shows after the bracket's column.
    fn content_text(buffer: &Buffer, row: usize) -> String {
        list_text(buffer, row).chars().skip(2).collect()
    }

    /// The bracket's column of screen row `row`: the cell right inside the
    /// frame of the list.
    fn bar(buffer: &Buffer, row: usize) -> (String, Color) {
        cell_at(buffer, 1, row as u16)
    }

    /// Asserts the task at `row` is marked only by the bar beside its lines.
    fn assert_task_bar(buffer: &Buffer, row: usize, marks: SelectionMarks) {
        for y in row..row + 3 {
            let (symbol, color) = bar(buffer, y);
            assert!(
                is_mark(&buffer[(1, y as u16)], "│", marks),
                "bar in row {y}: {symbol:?} with {color:?}\n{}",
                screen(buffer)
            );
        }
        let background = buffer[(1, row as u16)].bg;
        assert!(
            (row..row + 3).all(|y| {
                row_cells(buffer, y as u16, 1..layout::LIST_WIDTH - 1)
                    .all(|cell| cell.bg == background)
            }),
            "task selection does not alter its row background:\n{}",
            screen(buffer)
        );
    }

    /// Whether no cell inside the frame of the list is in reverse video (R7);
    /// the key caps of the bar below may be.
    fn no_reversed_in_list(buffer: &Buffer) -> bool {
        (2..usize::from(buffer.area.height) - 2).all(|row| none_reversed(list_cells(buffer, row)))
    }

    /// Two running tasks with labels.
    fn two_task_app() -> TaskApp {
        let mut app = app();
        let running = |id: &str, rank, step: &str, title: &str| {
            titled(
                with_runner(
                    with_controller(crate::task_app_support::task(id, "running", rank)),
                    ExecutionStatus::Running,
                    step,
                ),
                title,
            )
        };
        app.load(listing(
            vec![
                running("a", 1, "implement", "Refactor parser"),
                running("b", 2, "review", "Fix the lexer"),
            ],
            "c",
        ));
        app
    }

    /// A selected task keeps its three rows and only adds the left bar; moving
    /// the selection does not move either task.
    #[test]
    fn a_task_takes_two_rows_and_selection_only_adds_the_left_bar() {
        let mut app = two_task_app();
        let buffer = render(120, 30, &mut app, &Styles::new(false));
        let first = list_row(&buffer, "Refactor parser");
        assert_eq!(first, 2, "selection adds no rows:\n{}", screen(&buffer));
        assert!(
            content_text(&buffer, first).starts_with("●  id:a"),
            "{:?}",
            content_text(&buffer, first)
        );
        assert!(
            content_text(&buffer, first + 1).starts_with("   Refactor parser"),
            "{:?}",
            content_text(&buffer, first + 1)
        );
        assert!(
            content_text(&buffer, first + 2).starts_with("   impleme"),
            "{:?}",
            content_text(&buffer, first + 2)
        );
        let second = list_row(&buffer, "Fix the lexer");
        assert_eq!(second, first + 3, "the tasks stay adjacent");
        assert_task_bar(&buffer, first, marks(true, false));
        assert_eq!(bar(&buffer, second).0, " ");
        assert!(
            list_text(&buffer, second + 3).trim().is_empty(),
            "nothing under the last task"
        );

        press(&mut app, KeyCode::Down);
        let buffer = render(120, 30, &mut app, &Styles::new(false));
        assert_eq!(list_row(&buffer, "Refactor parser"), first);
        assert_eq!(list_row(&buffer, "Fix the lexer"), second);
        assert_task_bar(&buffer, second, marks(true, false));
        assert_eq!(bar(&buffer, 2).0, " ");
        assert!(
            content_text(&buffer, 4).starts_with("   impleme"),
            "the first task's lines are adjacent:\n{}",
            screen(&buffer)
        );
    }

    #[test]
    fn task_rows_show_ticket_title_and_activity_age_that_advances_at_render_time() {
        use narsor_engine::orchestration::TaskState;

        let now = Utc.with_ymd_and_hms(2026, 10, 28, 12, 12, 0).unwrap();
        let mut subject = crate::task_app_support::task("task-abcdef1234", "running", 1);
        subject.ticket = Some("NAR-42".into());
        subject.title = Some("Refaktor parser".into());
        subject.state = TaskState::HumanNeeded;
        subject
            .attention
            .push(narsor_protocol::controller::AttentionItem {
                kind: AttentionKind::Approval,
                state_id: Some("review".into()),
                since: now - ChronoDuration::minutes(12),
                waiting_id: "approval-1".into(),
            });
        let mut app = app();
        app.load(listing(vec![subject], "c"));

        let render_at = |app: &mut TaskApp, now| {
            draw(120, 30, |frame| {
                layout::render_at(frame, app, &Styles::new(false), Instant::now(), now)
            })
        };
        let first = render_at(&mut app, now);
        let row = list_row(&first, "Refaktor parser");
        assert!(content_text(&first, row).contains("?  NAR-42"));
        assert!(content_text(&first, row + 1).starts_with("   Refaktor parser"));
        assert!(
            content_text(&first, row + 2).contains("12m"),
            "{}",
            screen(&first)
        );

        let later = render_at(&mut app, now + ChronoDuration::minutes(1));
        let later_row = list_row(&later, "Refaktor parser");
        assert!(
            content_text(&later, later_row + 2).contains("13m"),
            "{}",
            screen(&later)
        );
    }

    #[test]
    fn a_missing_ticket_uses_an_eleven_character_id_prefix_without_colour() {
        let subject = titled(
            with_controller(crate::task_app_support::task(
                "task-abcdef1234",
                "running",
                1,
            )),
            "No ticket",
        );
        let mut app = app();
        app.load(listing(vec![subject], "c"));
        let buffer = render(120, 30, &mut app, &Styles::new(true));
        let row = list_row(&buffer, "No ticket");
        assert!(
            content_text(&buffer, row).starts_with("●  id:task-abcdef"),
            "{}",
            screen(&buffer)
        );
    }

    /// R8: the label keeps its role on the third line.
    #[test]
    fn the_labels_keep_their_roles_on_the_second_line() {
        let mut app = app();
        let offline = titled(
            with_runner(
                crate::task_app_support::task("a", "running", 1),
                ExecutionStatus::Running,
                "implement",
            ),
            "Offline task",
        );
        let step = titled(
            with_runner(
                with_controller(crate::task_app_support::task("b", "running", 2)),
                ExecutionStatus::Running,
                "review",
            ),
            "Step task",
        );
        let queued_tasks: Vec<_> = (3..=5)
            .map(|rank| titled(queued(&format!("q{rank}"), rank), &format!("Queued {rank}")))
            .collect();
        let mut tasks = vec![offline, step];
        tasks.extend(queued_tasks);
        app.load(listing(tasks, "c"));
        press(&mut app, KeyCode::End);
        let buffer = render(120, 30, &mut app, &Styles::new(false));
        let label = |title: &str, text: &str| {
            let row = list_row(&buffer, title) + 2;
            let line = content_text(&buffer, row);
            assert!(line.contains(text), "{line:?}");
            list_cells(&buffer, row)[7].fg
        };
        assert_eq!(label("Offline task", "implement"), Color::DarkGray);
        assert_eq!(label("Step task", "review"), Color::DarkGray);
    }

    /// R4a: `?` and `!` are bold and coloured and the title of their row is
    /// bold; a running or queued row is calm.
    #[test]
    fn rows_that_need_the_operator_are_loud() {
        let mut app = busy_app();
        let buffer = render(120, 30, &mut app, &Styles::new(false));
        let loud = |title: &str| {
            let y = list_row(&buffer, title) as u16;
            (bold_at(&buffer, 3, y), bold_at(&buffer, 6, y + 1))
        };
        assert_eq!(loud("NAR-12"), (true, true));
        assert_eq!(loud("NAR-9 "), (true, true));
        assert_eq!(loud("NAR-14"), (false, false));
        assert_eq!(loud("NAR-16"), (false, false));
        let question = list_row(&buffer, "NAR-12") as u16;
        assert_eq!(cell_at(&buffer, 3, question).1, Color::Yellow);
        let problem = list_row(&buffer, "NAR-9 ") as u16;
        assert_eq!(cell_at(&buffer, 3, problem), ("!".to_string(), Color::Red));
    }

    #[test]
    fn without_colour_the_loud_icons_keep_their_shape_and_weight() {
        let mut app = busy_app();
        let buffer = render(120, 30, &mut app, &Styles::new(true));
        for (title, glyph) in [("NAR-12", "?"), ("NAR-9 ", "!")] {
            let y = list_row(&buffer, title) as u16;
            assert_eq!(buffer[(3, y)].symbol(), glyph);
            assert!(bold_at(&buffer, 3, y), "{title}");
            assert!(bold_at(&buffer, 6, y + 1), "{title}");
        }
    }

    #[test]
    fn a_stale_loud_row_greys_the_colour_and_keeps_the_shape() {
        let mut app = busy_app();
        app.on_stream(Some(Err(ClientError::Unavailable("reset".into()))));
        let buffer = render(120, 30, &mut app, &Styles::new(false));
        let y = list_row(&buffer, "NAR-9 ") as u16;
        assert_eq!(
            cell_at(&buffer, 3, y),
            ("!".to_string(), Color::DarkGray),
            "stale data is grey"
        );
    }

    /// AE3: the third line names the step and the time in the state, and no
    /// word of the state.
    #[test]
    fn the_third_line_is_the_step_and_the_time() {
        let now = Utc.with_ymd_and_hms(2026, 10, 28, 12, 12, 0).unwrap();
        let mut running = with_runner(
            with_controller(crate::task_app_support::task("a", "running", 1)),
            ExecutionStatus::Running,
            "Review",
        );
        running.state_since = Some(now - ChronoDuration::minutes(130));
        let mut app = app();
        app.load(listing(vec![titled(running, "Refaktor")], "c"));
        let buffer = draw(120, 30, |frame| {
            layout::render_at(frame, &mut app, &Styles::new(false), Instant::now(), now)
        });
        let row = list_row(&buffer, "Refaktor");
        let third = content_text(&buffer, row + 2);
        assert!(third.starts_with("   Review · 2h 10m"), "{third:?}");
        assert!(!third.contains("running"), "{third:?}");
    }

    /// On a narrow list the step is cut and the time stays.
    #[test]
    fn a_narrow_list_cuts_the_step_and_keeps_the_time() {
        let now = Utc.with_ymd_and_hms(2026, 10, 28, 12, 12, 0).unwrap();
        let mut running = with_runner(
            with_controller(crate::task_app_support::task("a", "running", 1)),
            ExecutionStatus::Running,
            "a long implementation label that fills the row",
        );
        running.state_since = Some(now - ChronoDuration::minutes(130));
        let mut app = app();
        app.load(listing(vec![titled(running, "Refaktor")], "c"));
        let buffer = draw(120, 30, |frame| {
            layout::render_at(frame, &mut app, &Styles::new(false), Instant::now(), now)
        });
        let row = list_row(&buffer, "Refaktor");
        let third = content_text(&buffer, row + 2);
        let third = third.trim_end();
        assert!(third.contains('…'), "{third:?}");
        assert!(third.ends_with("2h 10m"), "{third:?}");
    }

    /// R14a: the header of the details draws the icon of the row and a word
    /// that belongs to it.
    #[test]
    fn the_header_of_the_details_says_the_state_of_the_icon() {
        use crate::task_app_support::task;
        use narsor_engine::orchestration::TaskState;
        let mut offline = with_runner(task("a", "running", 1), ExecutionStatus::Running, "edit");
        offline.controller = None;
        let mut failed = with_controller(task("a", "running", 1));
        failed.state = TaskState::Error;
        let asking = waiting(
            with_controller(task("a", "running", 1)),
            AttentionKind::Question,
        );
        let resuming = with_controller(crate::task_app_support::interrupted(
            "a",
            narsor_engine::orchestration::RunnerState::Running,
            1,
            true,
        ));
        let starting = with_controller(task("a", "provisioning", 1));
        let cases = [
            (offline, "⊘ blocked"),
            (failed, "! failed"),
            (asking, "? awaiting input"),
            (resuming, "↺ resuming"),
            (starting, "⟳ starting"),
            (
                with_runner(
                    with_controller(task("a", "running", 1)),
                    ExecutionStatus::Running,
                    "edit",
                ),
                "● running",
            ),
        ];
        for (task, expected) in cases {
            let mut app = app();
            app.load(listing(vec![titled(task, "NAR-1")], "c"));
            let screen = screen(&render(120, 30, &mut app, &Styles::new(false)));
            assert!(screen.contains(expected), "{expected}:\n{screen}");
        }
    }

    fn long_list(count: u32) -> Vec<narsor_engine::controller_protocol::TaskSummary> {
        (1..=count)
            .map(|rank| {
                titled(
                    with_runner(
                        with_controller(crate::task_app_support::task(
                            &format!("t{rank}"),
                            "running",
                            rank,
                        )),
                        ExecutionStatus::Running,
                        "implement",
                    ),
                    &format!("T-{rank:02}"),
                )
            })
            .collect()
    }

    /// Scrolling goes by whole tasks, with the selected one in view.
    #[test]
    fn a_long_list_scrolls_by_whole_tasks() {
        let mut app = app();
        app.load(listing(long_list(20), "c"));
        press(&mut app, KeyCode::End);
        let buffer = render(120, 31, &mut app, &Styles::new(true));
        let last = list_row(&buffer, "T-20");
        assert!(
            content_text(&buffer, last + 1).starts_with("   T-20"),
            "the last task shows its title:\n{}",
            screen(&buffer)
        );
        assert!(content_text(&buffer, last + 2).starts_with("   impleme"));
        assert_task_bar(&buffer, last, marks(true, true));
        // The first row inside the frame is a whole task.
        assert!(
            content_text(&buffer, 2).starts_with("●  id:t"),
            "{:?}\n{}",
            content_text(&buffer, 2),
            screen(&buffer)
        );
        assert!(content_text(&buffer, 4).starts_with("   impleme"));

        // Going up does not scroll while the tasks fit; neither task moves.
        let top = content_text(&buffer, 2);
        press(&mut app, KeyCode::Up);
        let buffer = render(120, 31, &mut app, &Styles::new(true));
        assert_eq!(content_text(&buffer, 2), top, "{}", screen(&buffer));
        assert_task_bar(&buffer, last - 3, marks(true, true));
        assert_eq!(list_row(&buffer, "T-19"), last - 3);
        assert_eq!(list_row(&buffer, "T-20"), last);
    }

    /// A new read — a task added at the end — moves neither the view nor the
    /// selected task.
    #[test]
    fn a_refresh_keeps_the_view_and_the_selected_row_in_place() {
        let mut app = app();
        app.load(listing(long_list(20), "c"));
        press(&mut app, KeyCode::End);
        for _ in 0..3 {
            press(&mut app, KeyCode::Up);
        }
        let before = render(120, 31, &mut app, &Styles::new(false));
        let selected = list_row(&before, "T-17");
        let top = content_text(&before, 2);

        app.load(listing(long_list(21), "d"));
        let after = render(120, 31, &mut app, &Styles::new(false));
        assert_eq!(content_text(&after, 2), top, "{}", screen(&after));
        assert_eq!(list_row(&after, "T-17"), selected);
        assert_task_bar(&after, selected, marks(true, false));
    }

    /// R10: the rows of tasks being sent have the same three lines and the
    /// bracket, and `not sent` is a problem.
    #[test]
    fn pending_rows_take_three_lines_and_not_sent_is_a_problem() {
        use narsor::tui::task_app::list::{PendingRow, PendingState, TaskList};
        let mut list = TaskList::new();
        for (id, state) in [("p1", PendingState::Sending), ("p2", PendingState::NotSent)] {
            list.push_pending(PendingRow {
                task_id: id.to_string(),
                title: format!("Pending {id}"),
                state,
                reason: None,
            });
        }
        let buffer = draw(layout::LIST_WIDTH, 10, |frame| {
            let area = frame.area();
            list.render(
                frame,
                area,
                &Styles::new(false),
                true,
                false,
                chrono::Utc::now(),
            )
        });
        let width = usize::from(buffer.area.width);
        let line =
            |row: usize| -> String { rows(&buffer)[row].chars().skip(3).take(width - 4).collect() };
        assert!(line(1).starts_with("↻  id:p1"), "{:?}", line(1));
        assert!(line(2).starts_with("   Pending p1"), "{:?}", line(2));
        assert!(line(3).starts_with("   sending…"), "{:?}", line(3));
        assert!(line(4).starts_with("!  id:p2"), "{:?}", line(4));
        assert!(line(5).starts_with("   Pending p2"), "{:?}", line(5));
        assert!(line(6).starts_with("   not sent"), "{:?}", line(6));
        let problem_x = rows(&buffer)[4]
            .chars()
            .position(|character| character == '!')
            .unwrap() as u16;
        assert_eq!(cell_at(&buffer, problem_x, 4).1, Color::Red);
        // The last pushed row is selected: it has only a bar.
        let cell = |x: u16, y: u16| cell_at(&buffer, x, y);
        assert_eq!(cell(1, 4), ("│".to_string(), Color::Cyan));
        assert_eq!(cell(1, 5), ("│".to_string(), Color::Cyan));
        assert_eq!(cell(1, 6), ("│".to_string(), Color::Cyan));
        assert_eq!(cell(1, 1).0, " ");
        assert!(none_reversed(buffer.content()));
    }
}

mod task_app_detail_render {
    use super::*;

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use narsor::api::ApiClient;
    use narsor::tui::conversation as conversation_projection;
    use narsor::tui::task_app::detail::DetailRead;
    use narsor::tui::task_app::tabs::conversation::{self, AttemptRead, Attempts, Conversation};
    use narsor::tui::task_app::{layout, StepFocus, TaskApp};
    use narsor::tui::transcript::{TranscriptEntry, TranscriptEntryId};
    use narsor_engine::controller_protocol::{ExecutionEventsResponse, QueueView};
    use narsor_engine::domain::ExecutionStatus;
    use narsor_engine::engine::{ConversationState, PositionStatus};
    use narsor_engine::orchestration::QueueReason;
    use narsor_protocol::api::{PositionUsage, TokenCounts};

    use crate::task_app_support::{
        execution_events, header_workspace, in_step_of_kind, listing, of_kind, offered, position,
        queued, task, timeline, titled, with_controller, with_harness_unavailable,
        with_header_workspaces, with_pr, with_runner,
    };

    fn app() -> TaskApp {
        let client = ApiClient::new("127.0.0.1:9".parse().unwrap(), "token");
        TaskApp::new(client, "local", None)
    }

    fn press(app: &mut TaskApp, code: KeyCode) {
        app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
    }

    fn render(app: &mut TaskApp, styles: &Styles) -> Buffer {
        render_at(app, styles, 120, 30)
    }

    const TITLE_ROW: usize = 2;
    const STATE_ROW: usize = 2;
    const USAGE_ROW: usize = STATE_ROW + 1;
    /// The rule over the workspaces, when the task has no usage line.
    const WORKSPACES_RULE_ROW: usize = STATE_ROW + 1;
    const WORKSPACE_ROW: usize = WORKSPACES_RULE_ROW + 1;
    /// After the status line, the rule and two workspaces.
    const TABS_ROW: usize = 7;
    const TAB_MARKER_ROW: usize = 8;

    fn render_at(app: &mut TaskApp, styles: &Styles, width: u16, height: u16) -> Buffer {
        draw(width, height, |frame| {
            layout::render(frame, app, styles, Instant::now())
        })
    }

    fn running_app() -> TaskApp {
        let mut app = app();
        let running = with_runner(
            with_controller(task("a", "running", 1)),
            ExecutionStatus::Running,
            "review",
        );
        app.load(listing(
            vec![with_header_workspaces(
                titled(running, "NAR-12 Zmiana API zamówień"),
                vec![
                    with_pr(
                        header_workspace("code", "orders-api", "feat/nar-12-orders"),
                        "https://gitlab.example/g/api/-/merge_requests/42",
                    ),
                    header_workspace("docs", "orders-docs", "main"),
                ],
            )],
            "c",
        ));
        let steps = ["plan", "edit", "review", "test", "ship"];
        let positions = steps
            .iter()
            .map(|state| {
                let status = match *state {
                    "review" => PositionStatus::InProgress,
                    "plan" | "edit" => PositionStatus::Succeeded,
                    _ => PositionStatus::Succeeded,
                };
                position(state, status)
            })
            .collect();
        app.on_detail_read(
            "a",
            1,
            DetailRead::Timeline(Ok(timeline("a", positions, Some("review #1")))),
        );
        press(&mut app, KeyCode::Enter);
        app
    }

    #[test]
    fn the_header_of_a_running_task_shows_the_status_the_step_and_each_workspace() {
        let mut app = running_app();
        let buffer = render(&mut app, &Styles::new(false));
        let rows = rows(&buffer);
        let state = &rows[STATE_ROW];
        assert!(state.contains("● running"), "{state}");
        assert!(state.contains("step 3 · review"), "{state}");
        assert!(!state.contains("3/5"), "{state}");
        assert!(state.contains("implement-feature v3"), "{state}");
        assert!(
            screen(&buffer)
                .matches("NAR-12 Zmiana API zamówień")
                .count()
                == 1,
            "the title is on the edge only"
        );
        let code = &rows[WORKSPACE_ROW];
        assert!(code.contains("│  [code] orders-api"), "{code}");
        assert!(code.contains("orders-api"), "{code}");
        assert!(code.contains("⎇ feat/nar-12-orders → main"), "{code}");
        assert!(code.contains("#42 ↗") && !code.contains("PR"), "{code}");
        let docs = &rows[WORKSPACE_ROW + 1];
        assert!(
            docs.contains("[docs]") && docs.contains("orders-docs"),
            "{docs}"
        );
        assert!(
            !docs.contains("→"),
            "one name when branch is the base: {docs}"
        );
        assert!(!docs.contains('—'), "no pull request, no dash: {docs}");
        assert!(!state.contains("no slot"), "{state}");
        let tabs = &rows[TABS_ROW];
        for tab in [
            "Progress",
            "Conversation",
            "Events",
            "Conductor",
            "State",
            "Info",
        ] {
            assert!(tabs.contains(tab), "{tab} in {tabs}");
        }
        assert!(!tabs.contains("tracking"), "{tabs}");
        assert!(
            tabs.find("Conversation").unwrap() < tabs.find("Progress").unwrap(),
            "Conversation is the first tab: {tabs}"
        );
        let selected_byte = tabs.find("Conversation").unwrap();
        let selected_start = tabs[..selected_byte].chars().count();
        assert_eq!(
            rows[TAB_MARKER_ROW]
                .chars()
                .skip(selected_start)
                .take("Conversation".len())
                .collect::<String>(),
            "━━━━━━━━━━━━",
            "the focused marker spans the selected title only"
        );

        let no_color = render_at(&mut app, &Styles::new(true), 120, 30);
        let no_color_rows = super::rows(&no_color);
        assert_eq!(
            no_color_rows[TAB_MARKER_ROW].chars().nth(selected_start),
            Some('━')
        );
        assert!(bold_at(&no_color, selected_start as u16, TABS_ROW as u16));

        press(&mut app, KeyCode::Esc);
        let unfocused_rows = super::rows(&render(&mut app, &Styles::new(false)));
        assert_eq!(
            unfocused_rows[TAB_MARKER_ROW].chars().nth(selected_start),
            Some('━'),
            "the segment is heavy in both cases"
        );
    }

    #[test]
    fn the_header_and_the_tab_bar_have_no_background_and_sit_between_two_rules() {
        let mut app = running_app();
        let buffer = render_at(&mut app, &Styles::new(false), 120, 40);
        let tabs_y = u16::try_from(row_of(&buffer, "Progress")).unwrap();
        let first_y = u16::try_from(row_of(&buffer, "● running")).unwrap();
        assert_eq!(first_y, 2, "no blank row above the header");
        for y in first_y..=tabs_y + 1 {
            for cell in row_cells(&buffer, y, layout::LIST_WIDTH + 1..buffer.area.width - 1) {
                assert_eq!(cell.bg, Color::Reset, "row {y}");
            }
        }
        let rows = rows(&buffer);
        let upper = &rows[usize::from(tabs_y) - 1];
        let lower = &rows[usize::from(tabs_y) + 1];
        assert!(
            upper.contains("├─") && upper.trim_end().ends_with('┤'),
            "{upper}"
        );
        assert!(
            lower.contains("├─") && lower.contains('━') && lower.trim_end().ends_with('┤'),
            "{lower}"
        );
    }

    #[test]
    fn the_rules_follow_the_frame_role_and_the_segment_the_keys() {
        let mut app = running_app();
        let styles = Styles::new(false);
        let focus = styles.of(narsor::tui::style::Role::Focus).fg;
        let done = styles.of(narsor::tui::style::Role::Done).fg;
        let rule_fg = |buffer: &Buffer, y: usize| {
            row_cells(
                buffer,
                u16::try_from(y).unwrap(),
                layout::LIST_WIDTH + 2..buffer.area.width - 2,
            )
            .find(|cell| cell.symbol() == "─")
            .map(|cell| cell.fg)
        };
        // Keys in the tab: the frame and the rules are in focus, the segment too.
        let buffer = render_at(&mut app, &styles, 120, 40);
        let tabs_y = row_of(&buffer, "Progress");
        assert_eq!(rule_fg(&buffer, tabs_y - 1), focus);
        assert_eq!(rule_fg(&buffer, tabs_y + 1), focus);
        let segment = row_cells(
            &buffer,
            u16::try_from(tabs_y + 1).unwrap(),
            0..buffer.area.width,
        )
        .find(|cell| cell.symbol() == "━")
        .unwrap();
        assert_eq!(Some(segment.fg), focus);
        assert!(segment.modifier.contains(ratatui::style::Modifier::BOLD));
        let rows_now = rows(&buffer);
        let names_at = rows_now[tabs_y]
            .find("Conversation")
            .map(|b| rows_now[tabs_y][..b].chars().count())
            .unwrap();
        let heavy_at = rows_now[tabs_y + 1]
            .chars()
            .position(|ch| ch == '━')
            .unwrap();
        assert_eq!(names_at, heavy_at, "the segment is under the active tab");
        // Keys on the list: the frame is grey, so are the rules; the segment is bold grey.
        press(&mut app, KeyCode::Esc);
        let buffer = render_at(&mut app, &styles, 120, 40);
        assert_eq!(rule_fg(&buffer, tabs_y - 1), done);
        assert_eq!(rule_fg(&buffer, tabs_y + 1), done);
        let segment = row_cells(
            &buffer,
            u16::try_from(tabs_y + 1).unwrap(),
            0..buffer.area.width,
        )
        .find(|cell| cell.symbol() == "━")
        .unwrap();
        assert_eq!(Some(segment.fg), done);
        assert!(segment.modifier.contains(ratatui::style::Modifier::BOLD));
        // The connectors stand on the frame.
        let joint = &buffer[(layout::LIST_WIDTH, u16::try_from(tabs_y - 1).unwrap())];
        assert_eq!(joint.symbol(), "├");
    }

    #[test]
    fn the_tabs_are_in_the_order_of_the_plan_and_the_keys_follow_it() {
        let mut app = running_app();
        let buffer = render_at(&mut app, &Styles::new(false), 120, 40);
        let tabs = &rows(&buffer)[row_of(&buffer, "Conversation")];
        let positions: Vec<usize> = [
            "Conversation",
            "Progress",
            "Events",
            "Conductor",
            "State",
            "Info",
        ]
        .iter()
        .map(|tab| tabs.find(tab).unwrap())
        .collect();
        assert!(positions.windows(2).all(|pair| pair[0] < pair[1]), "{tabs}");
    }

    fn app_with_workspaces(workspaces: Vec<narsor_protocol::display::WorkspaceHeader>) -> TaskApp {
        let mut app = app();
        let running = with_runner(
            with_controller(task("a", "running", 1)),
            ExecutionStatus::Running,
            "review",
        );
        app.load(listing(
            vec![with_header_workspaces(
                titled(running, "NAR-12"),
                workspaces,
            )],
            "c",
        ));
        press(&mut app, KeyCode::Enter);
        app
    }

    fn changed_workspace() -> narsor_protocol::display::WorkspaceHeader {
        let mut code = with_pr(
            header_workspace("code", "orders-api-gateway-service", "feat/nar-12-refactor"),
            "https://gitlab.example/g/api/-/merge_requests/42",
        );
        code.added = Some(120);
        code.removed = Some(34);
        code
    }

    fn code_row(app: &mut TaskApp, width: u16) -> String {
        let rows = rows(&render_at(app, &Styles::new(false), width, 30));
        let row = rows
            .iter()
            .find(|row| row.contains("│  [code]"))
            .unwrap_or_else(|| panic!("no workspace row in {rows:#?}"));
        row[row.find("│  [code]").unwrap()..].to_string()
    }

    #[test]
    fn a_narrower_terminal_cuts_the_workspace_row_in_a_fixed_order() {
        let mut app = app_with_workspaces(vec![changed_workspace()]);
        let full = code_row(&mut app, 120);
        assert!(full.contains("⎇ feat/nar-12-refactor → main"), "{full}");
        assert!(full.contains("+120 −34"), "{full}");

        let no_base = code_row(&mut app, 84);
        assert!(
            !no_base.contains("→"),
            "the base branch goes first: {no_base}"
        );
        assert!(no_base.contains("feat/nar-12-refactor") && no_base.contains("+120 −34"));

        let no_changes = code_row(&mut app, 76);
        assert!(
            !no_changes.contains("+120"),
            "then the changes: {no_changes}"
        );
        assert!(no_changes.contains("feat/nar-12-refactor"), "{no_changes}");

        let cut_branch = code_row(&mut app, 68);
        assert!(!cut_branch.contains("feat/nar-12-refactor"), "{cut_branch}");
        assert!(
            cut_branch.contains("feat/nar-12-ref") && cut_branch.contains('…'),
            "then the branch: {cut_branch}"
        );
        assert!(
            cut_branch.contains("orders-api-gateway-service"),
            "{cut_branch}"
        );

        let mut long = changed_workspace();
        long.repo = "orders-api-gateway-service-for-the-wholesale-department".into();
        let mut app = app_with_workspaces(vec![long]);
        let cut_repo = code_row(&mut app, 66);
        assert!(
            cut_repo.contains("orders-api-gateway-service-for"),
            "{cut_repo}"
        );
        assert!(
            !cut_repo.contains("wholesale-department"),
            "then the repository: {cut_repo}"
        );
        for row in [&cut_branch, &cut_repo] {
            assert!(row.contains("[code]") && row.contains("#42 ↗"), "{row}");
        }
    }

    #[test]
    fn the_header_has_a_row_for_each_workspace() {
        let names = ["one", "two", "three", "four", "five"];
        let mut app = app_with_workspaces(
            names
                .iter()
                .map(|name| header_workspace(name, &format!("repo-{name}"), "main"))
                .collect(),
        );
        let rows = rows(&render(&mut app, &Styles::new(false)));
        for (at, name) in names.iter().enumerate() {
            assert!(
                rows[WORKSPACE_ROW + at].contains(&format!("repo-{name}")),
                "{}",
                rows[WORKSPACE_ROW + at]
            );
        }
        assert!(
            rows[WORKSPACES_RULE_ROW].contains("── workspaces ──"),
            "{}",
            rows[WORKSPACES_RULE_ROW]
        );
        assert!(rows[WORKSPACE_ROW + names.len() + 1].contains("Progress"));
    }

    #[test]
    fn a_grey_rule_says_workspace_or_workspaces_over_the_rows() {
        let workspace = |name: &str| header_workspace(name, &format!("repo-{name}"), "main");
        let cases = [
            (vec![workspace("code")], Some("── workspace ──")),
            (
                vec![workspace("code"), workspace("docs")],
                Some("── workspaces ──"),
            ),
            (vec![], None),
        ];
        for (workspaces, label) in cases {
            let mut app = app_with_workspaces(workspaces);
            let buffer = render(&mut app, &Styles::new(false));
            let rows = rows(&buffer);
            let rule = &rows[WORKSPACES_RULE_ROW];
            let Some(label) = label else {
                assert!(
                    !rule.contains("workspace"),
                    "no workspaces, no rule: {rule}"
                );
                continue;
            };
            assert!(rule.contains(label), "{label} in {rule}");
            assert!(
                rule.contains("│   ── ") && rule.trim_end().ends_with("─  │"),
                "a blank cell at each end: {rule}"
            );
            let x = u16::try_from(rule[..rule.find("──").unwrap()].chars().count()).unwrap();
            let y = u16::try_from(WORKSPACES_RULE_ROW).unwrap();
            assert_eq!(buffer[(x, y)].fg, Color::DarkGray, "{rule}");
            assert!(
                rows[WORKSPACE_ROW].contains("[code] repo-code"),
                "{rows:#?}"
            );
        }
    }

    /// The cell where `needle` starts on the workspace row of `buffer`.
    fn workspace_cell(buffer: &Buffer, needle: &str) -> ratatui::buffer::Cell {
        let rows = rows(buffer);
        let (y, row) = rows
            .iter()
            .enumerate()
            .find(|(_, row)| row.contains("[code]"))
            .unwrap_or_else(|| panic!("no workspace row in {rows:#?}"));
        let byte = row
            .find(needle)
            .unwrap_or_else(|| panic!("{needle} in {row}"));
        let x = u16::try_from(row[..byte].chars().count()).unwrap();
        buffer[(x, u16::try_from(y).unwrap())].clone()
    }

    fn ae3_workspace() -> narsor_protocol::display::WorkspaceHeader {
        let mut code = with_pr(
            header_workspace("code", "orders-api", "feat/x"),
            "https://gitlab.example/g/api/-/merge_requests/42",
        );
        code.added = Some(123);
        code.removed = Some(45);
        code
    }

    /// Covers AE3: the row, the colours of the changes and the link.
    #[test]
    fn the_workspace_row_has_coloured_changes_and_a_pull_request_link() {
        let mut app = app_with_workspaces(vec![ae3_workspace()]);
        let buffer = render_at(&mut app, &Styles::new(false), 120, 30);
        let row = rows(&buffer)
            .into_iter()
            .find(|row| row.contains("[code]"))
            .unwrap();
        assert!(
            row.contains("[code] orders-api · ⎇ feat/x → main · +123 −45 · #42 ↗"),
            "{row}"
        );
        assert_eq!(workspace_cell(&buffer, "+123").fg, Color::Green);
        assert_eq!(workspace_cell(&buffer, "−45").fg, Color::Red);

        app.detail_mut().set_hyperlinks(true);
        let linked = screen(&render_at(&mut app, &Styles::new(false), 120, 30));
        assert!(
            linked.contains(
                "\u{1b}]8;;https://gitlab.example/g/api/-/merge_requests/42\u{1b}\\#42 ↗\u{1b}]8;;\u{1b}\\"
            ),
            "{linked:?}"
        );
    }

    #[test]
    fn without_colour_the_changes_keep_their_signs_and_no_style() {
        let mut app = app_with_workspaces(vec![ae3_workspace()]);
        let buffer = render_at(&mut app, &Styles::new(true), 120, 30);
        for needle in ["+123", "−45"] {
            let cell = workspace_cell(&buffer, needle);
            assert_eq!(cell.fg, Color::Reset, "{needle}");
            assert!(!cell.modifier.contains(Modifier::BOLD), "{needle}");
        }
    }

    #[test]
    fn stale_data_greys_the_changes() {
        let mut app = app_with_workspaces(vec![ae3_workspace()]);
        app.on_stream(Some(Err(narsor::api::ClientError::Unavailable(
            "reset".into(),
        ))));
        let buffer = render_at(&mut app, &Styles::new(false), 120, 30);
        assert_eq!(workspace_cell(&buffer, "+123").fg, Color::DarkGray);
        assert_eq!(workspace_cell(&buffer, "−45").fg, Color::DarkGray);
    }

    #[test]
    fn a_link_without_a_number_shows_pr_and_the_arrow() {
        let mut code = header_workspace("code", "orders-api", "feat/x");
        code.pr_url = Some("https://example.com/review".into());
        let mut app = app_with_workspaces(vec![code]);
        let row = code_row(&mut app, 120);
        assert!(row.contains("PR ↗") && !row.contains('#'), "{row}");
    }

    #[test]
    fn only_one_known_change_count_shows_the_other_as_zero() {
        let mut code = ae3_workspace();
        code.removed = None;
        let mut app = app_with_workspaces(vec![code]);
        let row = code_row(&mut app, 120);
        assert!(row.contains("+123 −0"), "{row}");
    }

    #[test]
    fn the_columns_of_two_workspaces_line_up() {
        let mut long = ae3_workspace();
        long.name = "documentation".into();
        let mut app = app_with_workspaces(vec![ae3_workspace(), long]);
        let rows = rows(&render_at(&mut app, &Styles::new(false), 140, 30));
        let columns: Vec<usize> = ["⎇", "+123"]
            .iter()
            .map(|needle| {
                let found: Vec<usize> = rows
                    .iter()
                    .filter(|row| row.contains("⎇"))
                    .map(|row| row[..row.find(needle).unwrap()].chars().count())
                    .collect();
                assert_eq!(found.len(), 2, "{rows:#?}");
                assert_eq!(found[0], found[1], "{needle} in {rows:#?}");
                found[0]
            })
            .collect();
        assert!(columns[0] < columns[1]);
    }

    #[test]
    fn a_workspace_row_never_shows_an_address_that_is_not_http() {
        let mut hostile = header_workspace("code", "orders-api", "feat/x");
        hostile.pr = Some("42".into());
        hostile.pr_url = Some("javascript:alert(1)".into());
        let mut app = app_with_workspaces(vec![hostile]);
        let row = code_row(&mut app, 120);
        assert!(row.contains("#42") && !row.contains('↗'), "{row}");
        assert!(!row.contains("javascript"), "{row}");
    }

    #[test]
    fn a_queued_task_shows_its_workspaces_without_changes_or_a_pull_request() {
        let mut app = app();
        let mut docs = header_workspace("code", "orders-api", "main");
        docs.branch = None;
        app.load(listing(
            vec![with_header_workspaces(
                titled(queued("a", 1), "NAR-12"),
                vec![docs],
            )],
            "c",
        ));
        press(&mut app, KeyCode::Enter);
        let row = code_row(&mut app, 120);
        assert!(row.contains("orders-api") && row.contains("main"), "{row}");
        assert!(!row.contains("+") && !row.contains("PR"), "{row}");
    }

    #[test]
    fn a_title_the_edge_cuts_is_said_on_the_first_header_row_before_the_status_and_the_workspaces()
    {
        let title = "Przebudowa obsługi zamówień hurtowych wraz z migracją danych klientów";
        let mut app = labelled_app_with_workspaces(
            title,
            vec![
                header_workspace("code", "orders-api", "main"),
                header_workspace("docs", "orders-docs", "main"),
            ],
        );
        let rows = rows(&render_at(&mut app, &Styles::new(false), 60, 24));
        let edge = &rows[TITLE_ROW - 1];
        assert!(!edge.contains("migrac"), "the edge cuts the title: {edge}");
        // The first header row says more of the title than the edge; the
        // frame's width still cuts it, so its end is an ellipsis.
        assert!(
            rows[TITLE_ROW].contains("Przebudowa obsługi zamówień hurtowych wraz z migrac"),
            "{}",
            rows[TITLE_ROW]
        );
        let expected = ["● running", "── workspaces ──", "[code]", "[docs]"];
        for (offset, needle) in expected.iter().enumerate() {
            let row = &rows[TITLE_ROW + 1 + offset];
            assert!(row.contains(needle), "{needle} in {row}");
        }
    }

    /// A running task titled `title`, with `workspaces` in its header.
    fn labelled_app_with_workspaces(
        title: &str,
        workspaces: Vec<narsor_protocol::display::WorkspaceHeader>,
    ) -> TaskApp {
        let mut app = app();
        let mut running = with_runner(
            with_controller(task("a", "running", 1)),
            ExecutionStatus::Running,
            "review",
        );
        running.title = Some(title.to_string());
        app.load(listing(
            vec![with_header_workspaces(running, workspaces)],
            "c",
        ));
        press(&mut app, KeyCode::Enter);
        app
    }

    #[test]
    fn the_header_of_a_finished_task_without_a_slot_does_not_say_so_but_info_does() {
        let mut app = app();
        let mut finished = with_controller(task("a", "stopped", 1));
        finished.state = narsor_engine::orchestration::TaskState::Finished;
        finished.holds_slot = false;
        app.load(listing(vec![titled(finished, "NAR-12")], "c"));
        press(&mut app, KeyCode::Enter);
        let rows = rows(&render(&mut app, &Styles::new(false)));
        assert!(rows.iter().all(|row| !row.contains("no slot")), "{rows:#?}");

        app.detail_mut()
            .set_tab(narsor::tui::task_app::DetailTab::Info);
        let info = screen(&render(&mut app, &Styles::new(false)));
        assert!(info.contains("no slot"), "positive control: {info}");
    }

    #[test]
    fn a_frame_too_low_for_every_header_row_draws_no_rule_over_the_last_one() {
        let workspaces = (0..30)
            .map(|index| {
                with_pr(
                    header_workspace("code", &format!("repo-{index}"), "main"),
                    &format!("https://gitlab.example/g/api/-/merge_requests/{index}"),
                )
            })
            .collect();
        let mut app = app_with_workspaces(workspaces);
        app.detail_mut().set_hyperlinks(true);
        let buffer = render_at(&mut app, &Styles::new(false), 120, 20);
        let rows = rows(&buffer);
        let last = rows
            .iter()
            .rposition(|row| row.contains("repo-"))
            .expect("a workspace row");
        assert!(
            rows[last + 1].contains('╰'),
            "the header fills the frame, no rule over its last row: {}",
            rows[last + 1]
        );
        let text = screen(&buffer);
        assert!(
            text.matches("\u{1b}]8;;https://gitlab.example/g/api/-/merge_requests/")
                .count()
                > 1,
            "the links stay: {text:?}"
        );
    }

    #[test]
    fn a_fitted_title_keeps_the_task_id_visible() {
        let mut app = app();
        let running = with_runner(
            with_controller(task("RUN-1", "running", 1)),
            ExecutionStatus::Running,
            "review",
        );
        let title = format!("{} RUN-1", "a very long task title ".repeat(6));
        app.load(listing(vec![titled(running, &title)], "c"));
        press(&mut app, KeyCode::Enter);

        let rows = rows(&render_at(&mut app, &Styles::new(false), 60, 20));
        assert!(
            rows[TITLE_ROW].contains("…  RUN-1"),
            "identity survives fitting: {}",
            rows[TITLE_ROW]
        );
    }

    /// `running_app` whose steps reported `usage` (one entry per step).
    fn running_app_with_usage(usage: Vec<Option<PositionUsage>>) -> TaskApp {
        let mut app = running_app();
        let positions = usage
            .into_iter()
            .enumerate()
            .map(|(index, usage)| {
                let mut step = position(&format!("step{index}"), PositionStatus::Succeeded);
                step.usage = usage;
                step
            })
            .collect();
        app.on_detail_read(
            "a",
            1,
            DetailRead::Timeline(Ok(timeline("a", positions, None))),
        );
        app
    }

    fn reported(input: u64, output: u64, sub: (u64, u64), cost: f64) -> Option<PositionUsage> {
        let counts = |input, output| TokenCounts {
            input,
            output,
            ..TokenCounts::default()
        };
        Some(PositionUsage {
            total: Some(counts(input, output)),
            subagents: Some(counts(sub.0, sub.1)),
            subagent_count: Some(1),
            subagent_stats: None,
            cost_usd: Some(cost),
            ..PositionUsage::default()
        })
    }

    #[test]
    fn the_header_shows_what_the_task_used_in_a_row_above_the_workspaces() {
        let mut app = running_app_with_usage(vec![
            reported(80_000, 5_000, (30_000, 2_000), 0.8),
            None,
            reported(40_000, 3_000, (10_000, 1_000), 0.4),
        ]);
        let rows = rows(&render(&mut app, &Styles::new(false)));
        assert!(
            rows[USAGE_ROW + 2].contains("#42 ↗"),
            "after the usage and the rule: {}",
            rows[USAGE_ROW + 2]
        );
        assert!(
            rows[USAGE_ROW].contains("total $1.20 · ✨ $1.20 ↑120k ↓8k (👥 2 ↑40k ↓3k)"),
            "{}",
            rows[USAGE_ROW]
        );
        assert!(
            rows[TABS_ROW + 1].contains("Progress"),
            "{}",
            rows[TABS_ROW + 1]
        );
    }

    #[test]
    fn a_task_without_a_usage_report_keeps_the_header_as_it_was() {
        let mut app = running_app_with_usage(vec![None, None]);
        let rows = rows(&render(&mut app, &Styles::new(false)));
        assert!(rows[TABS_ROW].contains("Progress"), "{}", rows[TABS_ROW]);
    }

    #[test]
    fn a_narrow_header_drops_the_subagents_part_first() {
        let mut app = running_app_with_usage(vec![reported(120_000, 8_000, (40_000, 3_000), 1.2)]);
        let wide = rows(&render_at(&mut app, &Styles::new(false), 120, 30));
        assert!(wide[USAGE_ROW].contains("(👥 1 ↑40k ↓3k)"));

        // 60 columns leave 56 cells for the line: this one needs 57 with the
        // subagents and 41 without them.
        let mut app = running_app_with_usage(vec![reported(
            120_000_000,
            80_000_000,
            (40_000_000, 30_000_000),
            123_456.5,
        )]);
        let wide = rows(&render_at(&mut app, &Styles::new(false), 120, 30));
        assert!(
            wide[USAGE_ROW].contains("(👥 1 ↑40M ↓30M)"),
            "{}",
            wide[USAGE_ROW]
        );
        let narrow = rows(&render_at(&mut app, &Styles::new(false), 60, 30));
        let row = &narrow[USAGE_ROW];
        assert!(
            row.contains("total $123456.50 · ✨ $123456.50 ↑120M ↓80M"),
            "{row}"
        );
        assert!(!row.contains("👥"), "{row}");
    }

    #[test]
    fn a_usage_line_too_wide_even_without_the_subagents_is_cut_with_an_ellipsis() {
        let mut app = running_app_with_usage(vec![reported(
            120_000_000,
            80_000_000,
            (40_000_000, 30_000_000),
            1.0e15,
        )]);
        let rows = rows(&render_at(&mut app, &Styles::new(false), 60, 30));
        let row = &rows[USAGE_ROW];
        assert!(row.contains("total $1000000000000000.00"), "{row}");
        assert!(
            row.contains('…') && !row.contains("👥") && !row.contains('—'),
            "{row}"
        );
    }

    #[test]
    fn the_usage_row_comes_before_a_notice() {
        let mut app = app_without_the_default_harness("opencode");
        let mut step = position("review", PositionStatus::InProgress);
        step.usage = reported(1_000, 100, (0, 0), 0.1);
        app.on_detail_read(
            "a",
            1,
            DetailRead::Timeline(Ok(timeline("a", vec![step], Some("review #1")))),
        );
        let rows = rows(&render(&mut app, &Styles::new(false)));
        assert!(
            rows[USAGE_ROW].contains("total $0.10 · ✨ $0.10 ↑1k ↓100"),
            "{}",
            rows[USAGE_ROW]
        );
        assert!(
            rows[USAGE_ROW + 1].contains("opencode unavailable"),
            "{}",
            rows[USAGE_ROW + 1]
        );
        assert!(
            rows[USAGE_ROW + 2].contains("── workspaces ──"),
            "the notice stays above the workspaces: {}",
            rows[USAGE_ROW + 2]
        );
        assert!(
            rows[TABS_ROW + 2].contains("Progress"),
            "{}",
            rows[TABS_ROW + 2]
        );
    }

    #[test]
    fn a_long_task_id_is_fitted_to_the_header_width() {
        let mut app = app();
        let id = "A".repeat(128);
        let running = with_runner(
            with_controller(task(&id, "running", 1)),
            ExecutionStatus::Running,
            "review",
        );
        app.load(listing(vec![titled(running, "short title")], "c"));
        press(&mut app, KeyCode::Enter);

        let buffer = render_at(&mut app, &Styles::new(false), 60, 20);
        let screen = screen(&buffer);
        assert!(screen.contains(&"A".repeat(11)), "{screen}");
        assert!(
            !screen.contains(&"A".repeat(12)),
            "the frame's edge shows the first eleven characters of the id: {screen}"
        );
        assert!(
            rows(&buffer)[TITLE_ROW - 1..]
                .iter()
                .all(|row| row.chars().count() <= 60),
            "{screen}"
        );
    }

    /// `running_app`, but its runner cannot switch to `harness` and keeps
    /// `claude-code`.
    fn app_without_the_default_harness(harness: &str) -> TaskApp {
        let mut app = app();
        let running = with_harness_unavailable(
            with_runner(
                with_controller(task("a", "running", 1)),
                ExecutionStatus::Running,
                "review",
            ),
            harness,
            "claude-code",
            "backend 'k8s' runs only claude-code",
        );
        app.load(listing(
            vec![with_header_workspaces(
                titled(running, "NAR-12 Zmiana API zamówień"),
                vec![
                    header_workspace("code", "orders-api", "feat/nar-12-orders"),
                    header_workspace("docs", "orders-docs", "main"),
                ],
            )],
            "c",
        ));
        press(&mut app, KeyCode::Enter);
        app
    }

    // AE6: one line under the header says it; Info has the full reason; the
    // list has no attention marker for it.
    #[test]
    fn a_default_harness_the_task_cannot_use_is_one_line_in_the_header_and_a_row_in_info() {
        let mut app = app_without_the_default_harness("opencode");
        let buffer = render(&mut app, &Styles::new(false));
        let rows = rows(&buffer);
        assert!(rows[STATE_ROW].contains("● running"), "{}", rows[STATE_ROW]);
        let notice = USAGE_ROW;
        assert!(
            rows[notice].contains("opencode unavailable here — claude-code stays"),
            "{}",
            rows[notice]
        );
        for tab in ["Progress", "Info"] {
            assert!(
                rows[TABS_ROW + 1].contains(tab),
                "the tabs move down: {}",
                rows[TABS_ROW + 1]
            );
        }
        let column = rows[notice].find("opencode").unwrap();
        let column = u16::try_from(rows[notice][..column].chars().count()).unwrap();
        assert_eq!(
            buffer[(column, notice as u16)].fg,
            Color::Yellow,
            "the attention role"
        );
        // Not a problem: the counters and the list row carry no `!`.
        assert!(rows[0].contains("! 0"), "{}", rows[0]);
        let list_row = row_of(&buffer, "NAR-12");
        assert!(
            !rows[list_row].chars().take(28).any(|c| c == '!'),
            "{}",
            rows[list_row]
        );

        for _ in 0..5 {
            press(&mut app, KeyCode::Char(']'));
        }
        let info = screen(&draw(120, 50, |frame| {
            layout::render(frame, &mut app, &Styles::new(false), Instant::now())
        }));
        assert!(
            info.contains("opencode unavailable: backend 'k8s' runs only claude-code"),
            "{info}"
        );
    }

    #[test]
    fn without_an_unavailable_harness_there_is_no_extra_line() {
        let mut app = running_app();
        let rows = rows(&render(&mut app, &Styles::new(false)));
        assert!(rows[TABS_ROW].contains("Progress"), "{}", rows[TABS_ROW]);
        assert!(!rows.join("\n").contains("unavailable here"));
    }

    #[test]
    fn the_harness_line_is_cut_with_an_ellipsis_when_narrow() {
        let mut app = app_without_the_default_harness("a-harness-from-a-plugin");
        let buffer = draw(60, 20, |frame| {
            layout::render(frame, &mut app, &Styles::new(true), Instant::now())
        });
        let row = row_of(&buffer, "a-harness-from-a-plugin unavailable");
        let line = &rows(&buffer)[row];
        assert!(line.contains('…'), "{line}");
        assert!(!line.contains("claude-code stays"), "{line}");
    }

    #[test]
    fn the_axis_shows_what_each_step_used_and_keeps_subagents_in_its_first_row() {
        let steps = || {
            vec![
                reported(120_000, 8_000, (40_000, 3_000), 0.42),
                reported(2_100, 400, (0, 0), 0.03),
            ]
        };
        let mut app = running_app_with_usage(steps());
        app.detail_mut()
            .set_tab(narsor::tui::task_app::DetailTab::Progress);
        let wide = rows(&render_at(&mut app, &Styles::new(false), 200, 30));
        let row = |rows: &[String], needle: &str| {
            rows.iter()
                .position(|row| row.contains(needle))
                .unwrap_or_else(|| panic!("{needle:?} in\n{}", rows.join("\n")))
        };
        let step0 = row(&wide, "$0.42");
        assert!(
            wide[step0].contains("👥 1   ↑40k   ↓3k"),
            "{}",
            wide.join("\n")
        );
        assert!(wide[row(&wide, "$0.03")].contains("↑2.1k"));

        let mut app = running_app_with_usage(steps());
        app.detail_mut()
            .set_tab(narsor::tui::task_app::DetailTab::Progress);
        let narrow = rows(&render_at(&mut app, &Styles::new(false), 62, 30));
        let step0 = row(&narrow, "$0.42");
        assert!(narrow[step0].contains("↑120k"), "{}", narrow.join("\n"));
        assert!(!narrow[row(&narrow, "$0.03")].contains('👥'));
    }

    fn app_with_steps(steps: &[(&str, &str, Option<&str>)]) -> TaskApp {
        app_at_gate(steps, None)
    }

    /// [`app_with_steps`] with the task's gate automation overlay (R20).
    fn app_at_gate(
        steps: &[(&str, &str, Option<&str>)],
        gate: Option<serde_json::Value>,
    ) -> TaskApp {
        let mut app = app();
        let mut running = with_runner(
            with_controller(task("a", "running", 1)),
            ExecutionStatus::Running,
            steps.last().expect("a step").0,
        );
        running.gate_automation = gate.map(|gate| serde_json::from_value(gate).unwrap());
        app.load(listing(vec![titled(running, "NAR-12")], "c"));
        let positions = steps
            .iter()
            .enumerate()
            .map(|(index, (state, kind, by))| {
                let status = if index + 1 == steps.len() {
                    PositionStatus::InProgress
                } else {
                    PositionStatus::Succeeded
                };
                of_kind(position(state, status), kind, *by)
            })
            .collect();
        let current = format!("{} #1", steps.last().unwrap().0);
        app.on_detail_read(
            "a",
            1,
            DetailRead::Timeline(Ok(timeline("a", positions, Some(&current)))),
        );
        press(&mut app, KeyCode::Enter);
        app.detail_mut()
            .set_tab(narsor::tui::task_app::DetailTab::Progress);
        app
    }

    #[test]
    fn a_gate_whose_entry_script_failed_shows_failure_and_each_attempt_under_its_step() {
        let steps = [
            ("work", "agent", None),
            ("review", "decision", Some("human")),
        ];
        let failed = |attempt: u32| serde_json::json!({"attempt": attempt, "at": "2026-11-18T10:00:00Z", "error": "api down"});
        let gate = serde_json::json!({
            "step": "review", "queue": "mr", "episode": "input-1", "phase": "entry_failed",
            "hooks": [{
                "automation": "label", "hook": "in", "status": "failed",
                "attempts": 3, "max_attempts": 3, "last_error": "api down",
                "log": [failed(1), failed(2), failed(3)],
            }],
        });
        let mut app = app_at_gate(&steps, Some(gate));
        let on_screen = screen(&render_at(&mut app, &Styles::new(false), 160, 30));
        assert!(on_screen.contains("✗ 🧑🔀 review #1"), "{on_screen}");
        assert!(
            on_screen.contains("entry script label: attempt 3 of 3 failed: api down"),
            "{on_screen}"
        );
        for attempt in 1..=3 {
            let line = format!("entry · label · attempt {attempt} of 3 · ✗ api down");
            assert!(on_screen.contains(&line), "{line:?} in\n{on_screen}");
        }
        assert_eq!(
            on_screen.matches("review #").count(),
            2,
            "the attempts are lines of one step, not steps (axis and header): {on_screen}"
        );

        // A server from before the overlay: the runner status, unchanged.
        let mut app = app_with_steps(&steps);
        let on_screen = screen(&render_at(&mut app, &Styles::new(false), 160, 30));
        assert!(on_screen.contains("● 🧑🔀 review #1"), "{on_screen}");
        assert!(!on_screen.contains("entry script"), "{on_screen}");
    }

    #[test]
    fn the_axis_shows_the_icon_of_each_kind_after_the_status() {
        let mut app = app_with_steps(&[
            ("test", "script", None),
            ("rate", "profile", None),
            ("triage", "decision", Some("conductor")),
            ("work", "agent", None),
            ("hold", "wait", None),
            ("approval", "decision", Some("human")),
        ]);
        let screen = screen(&render(&mut app, &Styles::new(false)));
        for expected in [
            "✓ 💻 test #1",
            "✓ ⚖️ rate #1",
            "✓ ⚡🔀 triage #1",
            "✓ ✨ work #1",
            "✓ ✋ hold #1",
            "● 🧑🔀 approval #1",
        ] {
            assert!(screen.contains(expected), "{expected:?} in\n{screen}");
        }
    }

    #[test]
    fn a_step_of_no_known_kind_is_its_name_alone() {
        let mut app = app_with_steps(&[
            ("plan", "agent", None),
            ("odd", "none", None),
            ("old", "human", None),
        ]);
        let screen = screen(&render(&mut app, &Styles::new(false)));
        assert!(screen.contains("✓ ✨ plan #1"), "{screen}");
        for name in ["odd #1", "old #1"] {
            let at = screen
                .find(name)
                .unwrap_or_else(|| panic!("{name:?} in\n{screen}"));
            let before = &screen[..at];
            assert!(
                before.ends_with("✓ ") || before.ends_with("● "),
                "no icon and no indent before {name}: {before:?}"
            );
        }
    }

    #[test]
    fn the_axis_of_a_step_with_usage_keeps_the_names_in_one_column() {
        let mut app = running_app_with_usage(vec![
            reported(120_000, 8_000, (0, 0), 0.42),
            reported(2_100, 400, (0, 0), 0.03),
        ]);
        app.detail_mut()
            .set_tab(narsor::tui::task_app::DetailTab::Progress);
        let rows = rows(&render_at(&mut app, &Styles::new(false), 200, 30));
        let first = rows.iter().find(|row| row.contains("$0.42")).unwrap();
        let second = rows.iter().find(|row| row.contains("$0.03")).unwrap();
        let column = |row: &str| ratatui::text::Span::raw(&row[..row.find('$').unwrap()]).width();
        assert!(first.contains("✨ "), "{first}");
        assert_eq!(column(first), column(second), "{first}\n{second}");
    }

    #[test]
    fn the_step_header_says_the_kind_in_words_and_who_decides() {
        let mut app = app_with_steps(&[
            ("work", "agent", None),
            ("approval", "decision", Some("human")),
        ]);
        let on_screen = screen(&render(&mut app, &Styles::new(false)));
        assert!(
            on_screen.contains("🧑🔀 approval #1 · decision · human"),
            "{on_screen}"
        );
        let mut app = app_with_steps(&[("work", "agent", None)]);
        let text = screen(&render(&mut app, &Styles::new(false)));
        assert!(text.contains("✨ work #1 · agent"), "{text}");
    }

    #[test]
    fn a_narrow_axis_cuts_the_name_and_keeps_the_times_and_the_icon() {
        let mut app = app_with_steps(&[(
            "a-very-long-step-name-that-cannot-fit",
            "decision",
            Some("conductor"),
        )]);
        let rows = rows(&render_at(&mut app, &Styles::new(false), 60, 30));
        assert!(
            rows.iter().any(|row| row.contains("● ⚡🔀 a-v…")
                && row.contains("0s")
                && !row.contains("running")),
            "{}",
            rows.join("\n")
        );
    }

    #[test]
    fn a_narrow_axis_keeps_the_scales_icon_of_a_profile_step() {
        let mut app = app_with_steps(&[(
            "a-very-long-profile-step-name-that-cannot-fit",
            "profile",
            None,
        )]);
        let rows = rows(&render_at(&mut app, &Styles::new(false), 60, 30));
        assert!(
            rows.iter()
                .any(|row| row.contains("● ⚖️ a-ver…") && row.contains("0s")),
            "{}",
            rows.join("\n")
        );
    }

    #[test]
    fn the_task_list_and_the_task_header_name_the_kind_of_the_step() {
        let mut app = app();
        let running = in_step_of_kind(
            with_runner(
                with_controller(task("a", "running", 1)),
                ExecutionStatus::Running,
                "review",
            ),
            "decision",
            Some("human"),
        );
        app.load(listing(vec![titled(running, "NAR-12")], "c"));
        app.on_detail_read(
            "a",
            1,
            DetailRead::Timeline(Ok(timeline(
                "a",
                vec![
                    position("plan", PositionStatus::Succeeded),
                    of_kind(
                        position("review", PositionStatus::AwaitingDecision),
                        "decision",
                        Some("human"),
                    ),
                ],
                Some("review #1"),
            ))),
        );
        press(&mut app, KeyCode::Enter);
        let screen = screen(&render(&mut app, &Styles::new(false)));
        assert!(screen.contains("   🧑🔀 review"), "list:\n{screen}");
        assert!(screen.contains("step 2 · 🧑🔀 review"), "header:\n{screen}");
    }

    #[test]
    fn the_task_list_and_the_task_header_show_the_scale_for_a_profile_step() {
        let mut app = app();
        let running = in_step_of_kind(
            with_runner(
                with_controller(task("a", "running", 1)),
                ExecutionStatus::Running,
                "review",
            ),
            "profile",
            None,
        );
        app.load(listing(vec![titled(running, "NAR-12")], "c"));
        app.on_detail_read(
            "a",
            1,
            DetailRead::Timeline(Ok(timeline(
                "a",
                vec![
                    position("plan", PositionStatus::Succeeded),
                    of_kind(
                        position("review", PositionStatus::AwaitingDecision),
                        "profile",
                        None,
                    ),
                ],
                Some("review #1"),
            ))),
        );
        press(&mut app, KeyCode::Enter);
        let screen = screen(&render(&mut app, &Styles::new(false)));
        assert!(screen.contains("   ⚖️ review"), "list:\n{screen}");
        assert!(screen.contains("step 2 · ⚖️ review"), "header:\n{screen}");
    }

    #[test]
    fn a_task_whose_runner_names_no_kind_shows_the_step_name_alone() {
        let mut app = running_app();
        let screen = screen(&render(&mut app, &Styles::new(false)));
        assert!(screen.contains("   review"), "{screen}");
        assert!(screen.contains("step 3 · review"), "{screen}");
    }

    #[test]
    fn the_axis_has_a_row_per_step_and_brackets_the_selected_one() {
        let mut app = running_app();
        app.detail_mut()
            .set_tab(narsor::tui::task_app::DetailTab::Progress);
        let buffer = render(&mut app, &Styles::new(false));
        let screen = screen(&buffer);
        for expected in ["✓ ✨ plan #1", "✓ ✨ edit #1", "● ✨ review #1  "] {
            assert!(screen.contains(expected), "{expected:?} in\n{screen}");
        }
        assert!(!below_the_frame_title(&buffer).contains('▸'), "{screen}");
        // The axis is the left part of the details: the selected step's own heading is on the right.
        let row = |needle: &str| {
            rows(&buffer)
                .iter()
                .position(|row| {
                    row.chars()
                        .skip(30)
                        .take(30)
                        .collect::<String>()
                        .contains(needle)
                })
                .unwrap_or_else(|| panic!("{needle:?} is not on the axis"))
        };
        assert!(
            row("plan #1") < row("edit #1")
                && row("edit #1") < row("review #1")
                && row("review #1") < row("test #1")
        );
        assert_eq!(row("plan #1") + 1, row("edit #1"), "unselected steps stack");
        assert_eq!(
            row("edit #1") + 2,
            row("review #1"),
            "the rule above the selected step"
        );
        assert_eq!(
            row("review #1") + 2,
            row("test #1"),
            "the rule below the selected step"
        );
        // The keys are on the axis: a bracket in the focus role.
        assert_axis_bracket(&buffer, "● ✨ review #1  ", marks(true, false));
        assert!(no_reversed_on_the_axis(&buffer, "● ✨ review #1  "));
        // Without colour the same is said in words, glyphs and weight.
        let plain = render(&mut app, &Styles::new(true));
        assert_axis_bracket(&plain, "● ✨ review #1  ", marks(true, true));
        let (y, x) = spot(&plain, "● ✨ review #1  ");
        assert!(bold_at(&plain, x - 2, y) && bold_at(&plain, x, y - 1));
        assert!(no_reversed_on_the_axis(&plain, "● ✨ review #1  "));
    }

    /// AE1: the axis brackets the selected step and does not fill it.
    #[test]
    fn the_axis_brackets_the_selected_step_without_a_fill() {
        let mut app = running_app();
        app.detail_mut()
            .set_tab(narsor::tui::task_app::DetailTab::Progress);
        for no_color in [false, true] {
            let styles = Styles::new(no_color);
            let buffer = render(&mut app, &styles);
            assert_axis_bracket(&buffer, "● ✨ review #1  ", marks(true, no_color));
            let (y, x) = spot(&buffer, "● ✨ review #1  ");
            for row in y - 1..=y + 1 {
                assert!(
                    row_cells(&buffer, row, x - 2..x + 30).all(|cell| cell.bg == Color::Reset),
                    "no fill in row {row}:\n{}",
                    screen(&buffer)
                );
            }
        }
    }

    #[test]
    fn the_axis_row_has_the_times_after_the_name_and_no_status_word() {
        let mut app = running_app();
        app.detail_mut()
            .set_tab(narsor::tui::task_app::DetailTab::Progress);
        let buffer = render(&mut app, &Styles::new(false));
        let screen = screen(&buffer);
        for word in ["interrupted", "awaiting decision"] {
            assert!(!screen.contains(word), "{word:?} in\n{screen}");
        }
        let (y, x) = spot(&buffer, "✓ ✨ plan #1");
        let row = &rows(&buffer)[usize::from(y)];
        let axis: String = row.chars().skip(usize::from(x)).collect();
        let name_at = axis.find("plan #1").unwrap();
        let time_at = axis.find(':').unwrap();
        assert!(name_at < time_at, "{axis}");
    }

    #[test]
    fn hyperlinks_are_written_only_when_the_terminal_draws_them() {
        let mut app = running_app();
        let plain_buffer = render(&mut app, &Styles::new(false));
        let plain = screen(&plain_buffer);
        assert!(!plain.contains('\u{1b}'));

        app.detail_mut().set_hyperlinks(true);
        let buffer = render(&mut app, &Styles::new(false));
        let screen = screen(&buffer);
        assert!(
            screen.contains("\u{1b}]8;;https://gitlab.example/g/api/-/merge_requests/42\u{1b}\\#42 ↗\u{1b}]8;;\u{1b}\\"),
            "{:?}",
            rows(&buffer)[WORKSPACE_ROW]
        );
        assert_eq!(
            screen.matches("\u{1b}]8;;https").count(),
            1,
            "only the link with a target"
        );
        let row = &rows(&plain_buffer)[WORKSPACE_ROW];
        let byte = row.find("#42 ↗").unwrap();
        let column = u16::try_from(row[..byte].chars().count()).unwrap();
        let y = WORKSPACE_ROW as u16;
        let link_cell = (0..buffer.area.width)
            .find(|&x| buffer[(x, y)].symbol().starts_with("\u{1b}]8;;https://"));
        assert_eq!(
            link_cell,
            Some(column),
            "link hit region begins under its label"
        );
        assert!(buffer[(column, y)].symbol().contains("#42 ↗"));
    }

    #[test]
    fn hyperlinks_with_unsafe_targets_stay_plain_text() {
        for url in [
            "https://x.example/\u{1b}]8;;",
            "https://x.example/\u{202e}gnp",
            "https://x.example/\u{7}",
            "https://x.example/a b",
            "javascript:alert(1)",
        ] {
            let mut app = app();
            let running = with_runner(
                with_controller(task("a", "running", 1)),
                ExecutionStatus::Running,
                "review",
            );
            app.load(listing(
                vec![with_header_workspaces(
                    titled(running, "NAR-12"),
                    vec![with_pr(header_workspace("code", "orders-api", "main"), url)],
                )],
                "c",
            ));
            app.detail_mut().set_hyperlinks(true);
            let screen = screen(&render(&mut app, &Styles::new(false)));
            assert!(
                !screen.contains("\u{1b}]8"),
                "{url:?} must not become a hyperlink"
            );
        }
    }

    #[test]
    fn a_queued_task_says_it_has_not_started_and_where_it_waits() {
        let mut app = app();
        let waiting = narsor_waiting(queued("b", 2), 2, 2, 3);
        app.load(listing(
            vec![queued("a", 1), titled(waiting, "NAR-17")],
            "c",
        ));
        app.list_mut().select("b");
        press(&mut app, KeyCode::Enter);

        let buffer = render(&mut app, &Styles::new(false));
        let rows = rows(&buffer);
        assert!(
            rows[STATE_ROW].contains("waits for a slot (2/3)") && !rows[STATE_ROW].contains('#'),
            "{}",
            rows[STATE_ROW]
        );
        let screen = screen(&buffer);
        assert!(screen.contains("not started yet, queued"), "{screen}");

        // The other execution tabs say the same; Info shows what is there.
        press(&mut app, KeyCode::Char(']'));
        assert!(super::screen(&render(&mut app, &Styles::new(false))).contains("not started yet"));
        press(&mut app, KeyCode::Char(']'));
        assert!(super::screen(&render(&mut app, &Styles::new(false))).contains("not started yet"));
        for _ in 0..3 {
            press(&mut app, KeyCode::Char(']'));
        }
        let info = super::screen(&render(&mut app, &Styles::new(false)));
        assert!(
            info.contains("Sealed inputs") && info.contains("launch digest"),
            "{info}"
        );
    }

    fn narsor_waiting(
        mut task: narsor_engine::controller_protocol::TaskSummary,
        position: u32,
        running: u32,
        limit: u32,
    ) -> narsor_engine::controller_protocol::TaskSummary {
        let reason = QueueReason::WaitingForCapacity {
            position,
            running,
            limit,
        };
        task.queue = Some(QueueView {
            message: reason.describe(),
            reason,
            since: task.as_of,
        });
        task
    }

    #[test]
    fn a_controller_that_is_gone_shows_in_the_queue_line() {
        let mut app = app();
        let mut waiting = queued("a", 1);
        waiting.queue = Some(QueueView {
            reason: QueueReason::ControllerOffline,
            message: String::new(),
            since: waiting.as_of - chrono::Duration::minutes(4),
        });
        app.load(listing(vec![waiting], "c"));
        let buffer = render(&mut app, &Styles::new(false));
        assert!(
            rows(&buffer)[STATE_ROW].contains("controller offline 4m"),
            "{}",
            rows(&buffer)[STATE_ROW]
        );
    }

    #[test]
    fn an_archived_task_says_its_storage_is_gone() {
        let mut app = app();
        app.load(listing(vec![task("a", "archived", 1)], "c"));
        press(&mut app, KeyCode::Enter);
        let screen = screen(&render(&mut app, &Styles::new(false)));
        assert!(screen.contains("storage deleted at archive"), "{screen}");
    }

    #[test]
    fn events_that_cannot_be_read_say_why_in_their_tab() {
        let mut app = running_app();
        app.detail_mut()
            .set_tab(narsor::tui::task_app::DetailTab::Events);
        app.on_detail_read(
            "a",
            1,
            DetailRead::Events {
                after: 0,
                result: Ok(ExecutionEventsResponse::Unavailable {
                    reason: narsor_engine::controller_protocol::ConversationUnavailableReason::RunnerUnreachable,
                    message: "the runner has not been heard from lately".into(),
                }),
            },
        );
        let screen = screen(&render(&mut app, &Styles::new(false)));
        assert!(
            screen.contains("events unavailable: the runner has not been heard from lately"),
            "{screen}"
        );
        // The rest of the screen is intact.
        assert!(screen.contains("NAR-12 Zmiana API zamówień"));
    }

    #[test]
    fn a_silent_runner_leaves_a_note_in_the_tab_and_the_connection_alone() {
        let mut app = running_app();
        app.detail_mut()
            .set_tab(narsor::tui::task_app::DetailTab::Events);
        let before = app.connection().status(std::time::Instant::now()).text;
        app.on_detail_read(
            "a",
            1,
            DetailRead::Events {
                after: 0,
                result: Err(narsor::tui::task_app::detail::runner_not_answering()),
            },
        );
        let screen = screen(&render(&mut app, &Styles::new(false)));
        assert!(screen.contains("the runner does not answer"), "{screen}");
        assert_eq!(
            app.connection().status(std::time::Instant::now()).text,
            before
        );
        // The rest of the screen is intact.
        assert!(screen.contains("NAR-12 Zmiana API zamówień"));
    }

    #[tokio::test]
    async fn a_read_that_the_runner_never_answers_is_cut_off_by_the_limit() {
        use narsor::tui::task_app::detail::{bounded_read, runner_not_answering};
        let started = std::time::Instant::now();
        let result: Result<(), _> =
            bounded_read(std::time::Duration::from_millis(30), std::future::pending()).await;
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        match (result, runner_not_answering()) {
            (
                Err(narsor::api::ClientError::Degraded { code, .. }),
                narsor::api::ClientError::Degraded { code: expected, .. },
            ) => assert_eq!(code, expected),
            (other, _) => panic!("expected the runner-silent failure, got {other:?}"),
        }
        let answered = bounded_read(std::time::Duration::from_secs(5), async { Ok(7) }).await;
        assert_eq!(answered.unwrap(), 7);
    }

    #[test]
    fn the_conversation_tab_shows_a_message_for_a_task_without_one() {
        let mut app = running_app();
        app.detail_mut()
            .set_tab(narsor::tui::task_app::DetailTab::Conversation);
        let screen = screen(&render(&mut app, &Styles::new(false)));
        assert!(screen.contains("no conversation"), "{screen}");
    }

    /// `NAR-12` on *Conversation*, the keys in the details: `plan` done and
    /// `review` running, each with one line of its own conversation.
    fn conversation_of_two_steps() -> TaskApp {
        conversation_of_two_steps_saying(&["what the review said"])
    }

    fn conversation_of_two_steps_saying(review_lines: &[&str]) -> TaskApp {
        let mut app = running_app();
        press(&mut app, KeyCode::Enter);
        app.detail_mut()
            .set_tab(narsor::tui::task_app::DetailTab::Conversation);
        let mut plan = position("plan", PositionStatus::Succeeded);
        plan.conversation = ConversationState::Recorded;
        let mut review = position("review", PositionStatus::InProgress);
        review.conversation = ConversationState::Recorded;
        let read = |lines: &[&str]| AttemptRead {
            entries: vec![entry("1", lines)],
            next_entry: 1,
            closed: false,
            truncated_tail: false,
            complete: true,
            no_record: false,
            source: narsor_engine::controller_protocol::ExecutionEventsSource::Runner,
            recorded_at: None,
        };
        app.on_detail_reads(
            "a",
            1,
            vec![
                DetailRead::Timeline(Ok(timeline("a", vec![plan, review], Some("review #1")))),
                DetailRead::Attempt {
                    attempt_id: "act-plan".into(),
                    from: 0,
                    result: Ok(read(&["what the plan said"])),
                },
                DetailRead::Attempt {
                    attempt_id: "act-review".into(),
                    from: 0,
                    result: Ok(read(review_lines)),
                },
            ],
        );
        app
    }

    #[test]
    fn the_conversation_tab_has_the_steps_newest_first_right_under_the_tabs() {
        let styles = Styles::new(false);
        let mut app = conversation_of_two_steps();
        let buffer = render(&mut app, &styles);
        let rows = rows(&buffer);
        // No rule over the steps: the tab bar's rule is right above them.
        let strip = TAB_MARKER_ROW + 1;
        let text = &rows[strip];
        let (review, plan) = (text.find("● ✨ review #1"), text.find("✓ ✨ plan #1"));
        assert!(review.is_some() && plan.is_some(), "{}", screen(&buffer));
        assert!(review < plan, "newest first: {text}");
        assert!(text.contains("review #1 · ✓ ✨ plan #1"), "{text}");
        let rule = &rows[strip + 1];
        let details = &rule[rule.find('─').unwrap()..];
        assert!(
            details
                .trim_end_matches('│')
                .trim_end()
                .chars()
                .all(|c| c == '─' || c == '━')
                && details.chars().filter(|&c| c == '─').count() > 60,
            "a full rule under the steps:\n{}",
            screen(&buffer)
        );
        assert!(
            rows[..=strip + 1]
                .iter()
                .all(|row| !row.contains("tracking")
                    && !row.contains("[f]")
                    && !row.contains("manually")),
            "the follow state is not over the conversation:\n{}",
            screen(&buffer)
        );
        let screen_text = screen(&buffer);
        assert!(
            screen_text.contains("what the review said"),
            "{screen_text}"
        );
        assert!(!screen_text.contains("what the plan said"), "{screen_text}");
        let (y, x) = spot(&buffer, "review #1 ·");
        let selected = &buffer[(x, y)];
        assert!(
            selected.modifier.contains(Modifier::BOLD)
                && !selected.modifier.contains(Modifier::UNDERLINED),
            "the selected step is bold without an underline"
        );
        assert_eq!(
            buffer[(x, y + 1)].symbol(),
            "━",
            "the segment is under the selected step"
        );
        let (y, x) = spot(&buffer, "plan #1");
        assert!(!buffer[(x, y)].modifier.contains(Modifier::UNDERLINED));
    }

    /// The activity row under the conversation: its row, its glyph and the
    /// colour of the glyph.
    fn activity_row(app: &mut TaskApp, styles: &Styles) -> (usize, String, String, Color) {
        let buffer = render(app, styles);
        let row = row_of(&buffer, "agent ");
        let (y, x) = spot(&buffer, "agent ");
        let glyph = &buffer[(x - 2, y)];
        (
            row,
            rows(&buffer)[row].clone(),
            glyph.symbol().to_string(),
            glyph.fg,
        )
    }

    /// Like `activity_row`, for a row that reads `words`.
    fn activity_row_of(
        app: &mut TaskApp,
        styles: &Styles,
        words: &str,
    ) -> (usize, String, String, Color) {
        let buffer = render(app, styles);
        let row = row_of(&buffer, words);
        let (y, x) = spot(&buffer, words);
        let glyph = &buffer[(x - 2, y)];
        (
            row,
            rows(&buffer)[row].clone(),
            glyph.symbol().to_string(),
            glyph.fg,
        )
    }

    #[test]
    fn a_running_step_moves_the_activity_row_which_says_how_to_follow_again() {
        let styles = Styles::new(false);
        let mut app = conversation_of_two_steps();
        press(&mut app, KeyCode::Char('f'));

        let (row, text, first, colour) = activity_row(&mut app, &styles);
        app.advance_animation();
        let (_, _, second, _) = activity_row(&mut app, &styles);

        assert!(text.contains("agent works · f turn tracking on"), "{text}");
        assert_ne!(first, second, "the glyph moves from one tick to the next");
        assert_eq!(
            colour,
            styles.of(narsor::tui::style::Role::Attention).fg.unwrap()
        );
        let screen_text = screen(&render(&mut app, &styles));
        let below = screen_text
            .lines()
            .position(|line| line.contains("what the review said"));
        assert!(
            below.is_some_and(|text_row| text_row < row),
            "the row is under the text:\n{screen_text}"
        );
    }

    #[test]
    fn a_step_that_does_not_run_stands_still_in_colour() {
        let styles = Styles::new(false);
        // Following, on the running step; then the finished step by hand,
        // which ends the following.
        for (keys, words, role) in [
            (
                &[][..],
                "agent works · tracking",
                narsor::tui::style::Role::Live,
            ),
            (
                &[KeyCode::Right][..],
                "agent does not work · f turn tracking on",
                narsor::tui::style::Role::Attention,
            ),
        ] {
            let mut app = conversation_of_two_steps();
            for key in keys {
                press(&mut app, *key);
            }
            let (_, text, first, colour) = activity_row(&mut app, &styles);
            app.advance_animation();
            let (_, _, second, _) = activity_row(&mut app, &styles);
            assert!(text.contains(words), "{text}");
            assert_eq!(colour, styles.of(role).fg.unwrap(), "{text}");
            let works = words.starts_with("agent works");
            assert_eq!(first != second, works, "{text}: moves only while it works");
            if !works {
                assert_eq!(first, "⠿", "the standing glyph");
            }
        }
    }

    #[test]
    fn one_blank_row_separates_the_activity_row_from_the_conversation() {
        let styles = Styles::new(false);
        let lines: Vec<String> = (1..=80).map(|n| format!("review line {n}")).collect();
        let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
        let mut app = conversation_of_two_steps_saying(&lines);
        let (row, _, _, _) = activity_row(&mut app, &styles);
        let rows = rows(&render(&mut app, &styles));
        assert!(rows[row - 2].contains("review line"), "{}", rows[row - 2]);
        assert!(!rows[row - 1].contains("review line"), "{}", rows[row - 1]);
    }

    #[test]
    fn progress_has_an_activity_row_with_its_own_follow_state() {
        let styles = Styles::new(false);
        use narsor::tui::style::Role;
        // (keys on the timeline, words, role)
        for (keys, words, role) in [
            (&[][..], "agent works · tracking", Role::Live),
            (
                &[KeyCode::Up][..],
                "agent does not work · f turn tracking on",
                Role::Attention,
            ),
            (
                &[KeyCode::Up, KeyCode::Down, KeyCode::Char('f')][..],
                "agent works · tracking",
                Role::Live,
            ),
        ] {
            let mut app = conversation_of_two_steps();
            app.detail_mut()
                .set_tab(narsor::tui::task_app::DetailTab::Progress);
            for key in keys {
                press(&mut app, *key);
            }
            let (row, text, first, colour) = activity_row_of(&mut app, &styles, words);
            app.advance_animation();
            let (_, _, second, _) = activity_row_of(&mut app, &styles, words);
            assert!(text.contains(words), "{words}: {text}");
            assert_eq!(colour, styles.of(role).fg.unwrap(), "{text}");
            let works = words.starts_with("agent works");
            assert_eq!(first != second, works, "{text}: moves only while it works");
            let buffer = render(&mut app, &styles);
            let rows = rows(&buffer);
            assert!(
                rows[row - 1]
                    .trim_matches(|c: char| c == ' ' || c == '│')
                    .is_empty(),
                "{}",
                rows[row - 1]
            );
            assert!(!rows[row - 2].trim().is_empty());
            assert!(!rows
                .iter()
                .any(|line| line.contains("follows [f]") || line.contains("manually [f]")));
        }
    }

    #[test]
    fn right_shows_the_older_step_and_left_the_newer_one() {
        let styles = Styles::new(false);
        let mut app = conversation_of_two_steps();
        press(&mut app, KeyCode::Right);
        let buffer = render(&mut app, &styles);
        let screen_text = screen(&buffer);
        assert!(screen_text.contains("what the plan said"), "{screen_text}");
        assert!(
            !screen_text.contains("what the review said"),
            "{screen_text}"
        );
        let (y, x) = spot(&buffer, "plan #1");
        assert_eq!(buffer[(x, y + 1)].symbol(), "━");

        press(&mut app, KeyCode::Left);
        let screen_text = screen(&render(&mut app, &styles));
        assert!(
            screen_text.contains("what the review said"),
            "{screen_text}"
        );
    }

    #[test]
    fn a_strip_of_wide_icons_keeps_the_selected_step_in_view() {
        use narsor::tui::task_app::tabs::conversation::{render_step_strip, Conversation};
        let positions: Vec<_> = (0..12)
            .map(|index| {
                of_kind(
                    position(&format!("step{index}"), PositionStatus::Succeeded),
                    "decision",
                    Some("conductor"),
                )
            })
            .collect();
        let mut conversation = Conversation::new("a");
        conversation.rebuild(&positions, &Attempts::default());
        let styles = Styles::new(false);
        let strip = |conversation: &Conversation| {
            let buffer = draw(40, 2, |frame| {
                render_step_strip(
                    frame,
                    Rect::new(0, 0, 40, 2),
                    &styles,
                    conversation,
                    true,
                    false,
                )
            });
            rows(&buffer)[0].clone()
        };
        let newest = strip(&conversation);
        assert!(newest.contains("⚡🔀 step11 #1"), "{newest}");
        for _ in 0..11 {
            conversation.select_older();
        }
        let oldest = strip(&conversation);
        assert!(oldest.contains("⚡🔀 step0 #1"), "{oldest}");
        assert!(!oldest.contains("step11"), "{oldest}");
    }

    #[test]
    fn a_strip_of_profile_steps_keeps_the_selected_step_in_view() {
        use narsor::tui::task_app::tabs::conversation::{render_step_strip, Conversation};
        let positions: Vec<_> = (0..12)
            .map(|index| {
                of_kind(
                    position(&format!("step{index}"), PositionStatus::Succeeded),
                    "profile",
                    None,
                )
            })
            .collect();
        let mut conversation = Conversation::new("a");
        conversation.rebuild(&positions, &Attempts::default());
        let styles = Styles::new(false);
        let strip = |conversation: &Conversation| {
            let buffer = draw(40, 2, |frame| {
                render_step_strip(
                    frame,
                    Rect::new(0, 0, 40, 2),
                    &styles,
                    conversation,
                    true,
                    false,
                )
            });
            rows(&buffer)[0].clone()
        };
        let newest = strip(&conversation);
        assert!(newest.contains("⚖️ step11 #1"), "{newest}");
        for _ in 0..11 {
            conversation.select_older();
        }
        let oldest = strip(&conversation);
        assert!(oldest.contains("⚖️ step0 #1"), "{oldest}");
        assert!(!oldest.contains("step11"), "{oldest}");
    }

    #[test]
    fn a_step_of_no_known_kind_has_no_icon_on_the_strip() {
        use narsor::tui::task_app::tabs::conversation::{render_step_strip, Conversation};
        let positions = [of_kind(
            position("odd", PositionStatus::Succeeded),
            "none",
            None,
        )];
        let mut conversation = Conversation::new("a");
        conversation.rebuild(&positions, &Attempts::default());
        let styles = Styles::new(false);
        let buffer = draw(40, 2, |frame| {
            render_step_strip(
                frame,
                Rect::new(0, 0, 40, 2),
                &styles,
                &conversation,
                true,
                false,
            )
        });
        assert!(
            rows(&buffer)[0].contains("✓ odd #1"),
            "{}",
            rows(&buffer)[0]
        );
    }

    #[test]
    fn a_narrow_strip_keeps_the_selected_step_in_view() {
        use narsor::tui::task_app::tabs::conversation::{render_step_strip, Conversation};
        let positions: Vec<_> = (0..12)
            .map(|index| position(&format!("step{index}"), PositionStatus::Succeeded))
            .collect();
        let mut conversation = Conversation::new("a");
        conversation.rebuild(&positions, &Attempts::default());
        let styles = Styles::new(false);
        let strip = |conversation: &Conversation| {
            let buffer = draw(40, 2, |frame| {
                render_step_strip(
                    frame,
                    Rect::new(0, 0, 40, 2),
                    &styles,
                    conversation,
                    true,
                    false,
                )
            });
            rows(&buffer)[0].clone()
        };
        let newest = strip(&conversation);
        assert!(newest.contains("step11 #1"), "{newest}");
        assert!(
            newest.trim_end().ends_with('…'),
            "more to the right: {newest}"
        );
        for _ in 0..11 {
            conversation.select_older();
        }
        let oldest = strip(&conversation);
        assert!(oldest.contains("step0 #1"), "{oldest}");
        assert!(
            oldest.trim_start().starts_with('…'),
            "more to the left: {oldest}"
        );
        assert!(!oldest.contains("step11"), "{oldest}");
        for width in 0..6 {
            draw(width, 2, |frame| {
                render_step_strip(
                    frame,
                    Rect::new(0, 0, width, 2),
                    &styles,
                    &conversation,
                    true,
                    false,
                )
            });
        }
    }

    #[test]
    fn text_from_the_workflow_and_the_runner_never_carries_terminal_controls() {
        let mut app = app();
        let hostile = |text: &str| text.replace('@', "\u{1b}[31m\u{202e}");
        let running = with_runner(
            with_controller(task("a", "running", 1)),
            ExecutionStatus::Running,
            "review",
        );
        app.load(listing(
            vec![with_header_workspaces(
                titled(running, &hostile("T@itle")),
                vec![with_pr(
                    header_workspace(&hostile("La@bel"), &hostile("Re@po"), &hostile("Bra@nch")),
                    "https://x.example/",
                )],
            )],
            "c",
        ));
        let mut step = position("st@ep", PositionStatus::Failed);
        step.label = hostile("st@ep #1");
        step.error = Some(hostile("bo@om"));
        app.on_detail_read(
            "a",
            1,
            DetailRead::Timeline(Ok(timeline("a", vec![step], None))),
        );
        press(&mut app, KeyCode::Enter);
        for _ in 0..5 {
            let screen = screen(&render(&mut app, &Styles::new(false)));
            assert!(
                !screen.contains('\u{1b}') && !screen.contains('\u{202e}'),
                "{screen}"
            );
            press(&mut app, KeyCode::Char(']'));
        }
    }

    // -----------------------------------------------------------------
    // The bracket on the axis (U6) and the bar of the transcripts and
    // *Events* (U8)
    // -----------------------------------------------------------------

    /// The row and the column where `needle` first shows on the screen.
    fn spot(buffer: &Buffer, needle: &str) -> (u16, u16) {
        let row = row_of(buffer, needle);
        let text = &rows(buffer)[row];
        let column = ratatui::text::Span::raw(&text[..text.find(needle).unwrap()]).width();
        (row as u16, u16::try_from(column).unwrap())
    }

    /// Asserts the axis row starting with `needle` is bracketed with
    /// `marks`, the rules checked at its first column.
    fn assert_axis_bracket(buffer: &Buffer, needle: &str, marks: SelectionMarks) {
        let (y, x) = spot(buffer, needle);
        // A step with no model, effort or harness is one row.
        assert_bracket(buffer, (x, y), 1, x + 1, marks);
    }

    /// Whether no cell of the axis around the row of `needle` is in reverse
    /// video (R7).
    fn no_reversed_on_the_axis(buffer: &Buffer, needle: &str) -> bool {
        let (y, x) = spot(buffer, needle);
        (y - 1..=y + 1).all(|row| none_reversed(row_cells(buffer, row, x - 2..x + 16)))
    }

    /// The bar beside the transcript row holding `needle`: the cell two
    /// columns to the left of its text.
    fn bar_position(buffer: &Buffer, needle: &str) -> (u16, u16) {
        let (y, x) = spot(buffer, needle);
        (
            x.checked_sub(4).expect("body indent and rail precede text"),
            y,
        )
    }

    fn bar_of(buffer: &Buffer, needle: &str) -> (String, Color) {
        let (bar_x, y) = bar_position(buffer, needle);
        cell_at(buffer, bar_x, y)
    }

    fn entry(id: &str, lines: &[&str]) -> TranscriptEntry {
        TranscriptEntry::new(
            TranscriptEntryId::from(id),
            lines.iter().map(|line| line.to_string()).collect(),
            id.as_bytes().to_vec(),
        )
        .with_header(format!("AGENT · {id}"))
    }

    /// The details of `NAR-12` on *Przebieg*: `review` running, with a
    /// recorded conversation of `entries`, the keys on the axis.
    fn recorded_app(entries: Vec<TranscriptEntry>) -> TaskApp {
        let mut app = app();
        let running = with_runner(
            with_controller(task("a", "running", 1)),
            ExecutionStatus::Running,
            "review",
        );
        app.load(listing(vec![titled(running, "NAR-12")], "c"));
        let mut done = position("plan", PositionStatus::Succeeded);
        done.conversation = ConversationState::Recorded;
        let mut review = position("review", PositionStatus::InProgress);
        review.conversation = ConversationState::Recorded;
        app.on_detail_read(
            "a",
            1,
            DetailRead::Timeline(Ok(timeline("a", vec![done, review], Some("review #1")))),
        );
        let next_entry = entries.len() as u64;
        app.on_detail_read(
            "a",
            1,
            DetailRead::Attempt {
                attempt_id: "act-review".into(),
                from: 0,
                result: Ok(AttemptRead {
                    entries,
                    next_entry,
                    closed: false,
                    truncated_tail: false,
                    complete: true,
                    no_record: false,
                    source: narsor_engine::controller_protocol::ExecutionEventsSource::Runner,
                    recorded_at: None,
                }),
            },
        );
        app.detail_mut()
            .set_tab(narsor::tui::task_app::DetailTab::Progress);
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.step_focus(), StepFocus::Axis);
        app
    }

    fn three_entries() -> Vec<TranscriptEntry> {
        ["1", "2", "3"]
            .iter()
            .map(|id| entry(id, &[&format!("line {id}")]))
            .collect()
    }

    /// AE1: in the step's conversation the selected entry's bar is cyan and
    /// the axis's bracket grey; after `Esc` the same cells hold a grey bar
    /// and the axis's bracket is cyan again.
    #[test]
    fn the_bar_and_the_bracket_follow_the_level_of_the_focus() {
        let mut app = recorded_app(three_entries());
        let on_the_axis = render(&mut app, &Styles::new(false));
        assert_axis_bracket(&on_the_axis, "● ✨ review #1  ", marks(true, false));
        assert_eq!(
            bar_of(&on_the_axis, "line 3"),
            ("│".to_string(), Color::DarkGray),
            "the keys are on the axis: the entry's bar is grey"
        );

        press(&mut app, KeyCode::Enter);
        assert_eq!(app.step_focus(), StepFocus::Conversation);
        press(&mut app, KeyCode::Up);
        let reading = render(&mut app, &Styles::new(false));
        let cell = spot(&reading, "line 2");
        assert_eq!(bar_of(&reading, "line 2"), ("│".to_string(), Color::Cyan));
        assert_eq!(bar_of(&reading, "line 3").0, " ");
        assert_axis_bracket(&reading, "● ✨ review #1  ", marks(false, false));
        assert!(no_reversed_on_the_axis(&reading, "● ✨ review #1  "));

        press(&mut app, KeyCode::Esc);
        assert_eq!(app.step_focus(), StepFocus::Axis);
        let back = render(&mut app, &Styles::new(false));
        assert_eq!(spot(&back, "line 2"), cell, "the entry stays where it was");
        assert_eq!(bar_of(&back, "line 2"), ("│".to_string(), Color::DarkGray));
        assert_axis_bracket(&back, "● ✨ review #1  ", marks(true, false));
    }

    /// AE6: without colour the weight tells the two levels apart.
    #[test]
    fn without_colour_the_weight_tells_the_levels_apart() {
        let mut app = recorded_app(three_entries());
        let on_the_axis = render(&mut app, &Styles::new(true));
        let (y, x) = spot(&on_the_axis, "● ✨ review #1  ");
        assert_eq!(cell_at(&on_the_axis, x - 2, y).0, "│");
        assert!(bold_at(&on_the_axis, x - 2, y));
        let (entry_bar_x, entry_y) = bar_position(&on_the_axis, "line 3");
        assert_eq!(cell_at(&on_the_axis, entry_bar_x, entry_y).0, "│");
        assert!(on_the_axis[(entry_bar_x, entry_y)]
            .modifier
            .contains(Modifier::DIM));

        press(&mut app, KeyCode::Enter);
        let reading = render(&mut app, &Styles::new(true));
        assert_eq!(cell_at(&reading, x - 2, y).0, "│");
        assert!(reading[(x - 2, y)].modifier.contains(Modifier::DIM));
        assert_eq!(cell_at(&reading, entry_bar_x, entry_y).0, "│");
        assert!(bold_at(&reading, entry_bar_x, entry_y));
        assert!(no_reversed_on_the_axis(&reading, "● ✨ review #1  "));
        assert!(none_reversed(row_cells(
            &reading,
            entry_y,
            entry_bar_x..entry_bar_x + 8
        )));
    }

    /// The keys on the list: the axis keeps its bracket, grey.
    #[test]
    fn with_the_keys_on_the_list_the_axis_bracket_is_grey() {
        let mut app = running_app();
        app.detail_mut()
            .set_tab(narsor::tui::task_app::DetailTab::Progress);
        press(&mut app, KeyCode::Esc);
        let buffer = render(&mut app, &Styles::new(false));
        assert_axis_bracket(&buffer, "● ✨ review #1  ", marks(false, false));
    }

    /// R11: at 60×20, with more steps than fit, the selected step is in
    /// view with both of its rules after `G` and after `g`.
    #[test]
    fn the_selected_step_and_its_rules_stay_in_view_on_a_small_screen() {
        let mut app = app();
        let running = with_runner(
            with_controller(task("a", "running", 1)),
            ExecutionStatus::Running,
            "s5",
        );
        app.load(listing(vec![titled(running, "NAR-12")], "c"));
        let steps: Vec<String> = (0..12).map(|index| format!("s{index}")).collect();
        let positions = steps
            .iter()
            .map(|state| position(state, PositionStatus::Succeeded))
            .collect();
        app.on_detail_read(
            "a",
            1,
            DetailRead::Timeline(Ok(timeline("a", positions, Some("s5 #1")))),
        );
        app.detail_mut()
            .set_tab(narsor::tui::task_app::DetailTab::Progress);
        press(&mut app, KeyCode::Enter);
        let small = |app: &mut TaskApp| {
            draw(60, 20, |frame| {
                layout::render(frame, app, &Styles::new(false), Instant::now())
            })
        };
        press(&mut app, KeyCode::End);
        let bottom = small(&mut app);
        assert_axis_bracket(&bottom, "✓ ✨ s11 #1  ", marks(true, false));
        press(&mut app, KeyCode::Home);
        let top = small(&mut app);
        assert_axis_bracket(&top, "✓ ✨ s0 #1  ", marks(true, false));
        assert!(!screen(&top).contains("s11 #1"), "{}", screen(&top));
    }

    /// *Conversation* of `review`'s `entries`, drawn 60×12 straight by the tab.
    fn conversation_tab(entries: Vec<TranscriptEntry>) -> Conversation {
        let mut review = position("review", PositionStatus::InProgress);
        review.conversation = ConversationState::Recorded;
        let next_entry = entries.len() as u64;
        let mut attempts = Attempts::default();
        attempts.apply(
            "act-review",
            1,
            0,
            Ok(AttemptRead {
                entries,
                next_entry,
                closed: false,
                truncated_tail: false,
                complete: true,
                no_record: false,
                source: narsor_engine::controller_protocol::ExecutionEventsSource::Runner,
                recorded_at: None,
            }),
        );
        let mut conversation = Conversation::new("a");
        conversation.rebuild(&[review], &attempts);
        conversation
    }

    fn draw_conversation(
        conversation: &mut Conversation,
        styles: &Styles,
        stale: bool,
        focused: bool,
    ) -> Buffer {
        draw_conversation_at(60, 12, conversation, styles, stale, focused)
    }

    fn draw_conversation_at(
        width: u16,
        height: u16,
        conversation: &mut Conversation,
        styles: &Styles,
        stale: bool,
        focused: bool,
    ) -> Buffer {
        draw(width, height, |frame| {
            conversation::render(
                frame,
                frame.area(),
                styles,
                conversation,
                stale,
                focused,
                narsor::tui::task_app::tabs::activity::Glyphs {
                    moving: "⠋",
                    still: "⠿",
                },
            );
        })
    }

    /// The entries of a real Claude Code recording, classified by the
    /// harness stream parser exactly as the executor stores them.
    fn recorded_claude_entries(name: &str) -> Vec<TranscriptEntry> {
        use narsor_engine::engine::{ClaudeCodeAdapter, HarnessAdapter};
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/claude-code")
            .join(name);
        let text = std::fs::read_to_string(&path).expect("a recording");
        let mut parser = ClaudeCodeAdapter::new()
            .stream_parser(narsor_engine::engine::actions::answer::AnswerShape::Choice);
        text.lines()
            .enumerate()
            .flat_map(|(index, line)| {
                use base64::Engine as _;
                let elements = parser.on_stdout_line(line.as_bytes());
                let subagent = parser.last_line_subagent();
                // Like the stdout loop: a usage report line is not recorded.
                if parser.take_usage().is_some() {
                    return Vec::new();
                }
                conversation_projection::transcript_entries(&narsor::api::ConversationEntryDto {
                    entry_number: index as u64 + 1,
                    timestamp: chrono::Utc::now(),
                    source: narsor::api::ConversationEntrySource::Stdout,
                    raw_base64: base64::engine::general_purpose::STANDARD.encode(line),
                    elements,
                    subagent,
                })
            })
            .collect()
    }

    /// An engine reprompt, the agent's answer, a conductor prompt and a
    /// person's answer, as the agent-conversation adapter projects them.
    fn prompts_of_three_authors() -> Vec<TranscriptEntry> {
        use narsor_protocol::chat::{ChatElement, PromptAuthor, PromptPurpose};
        let prompt = |author, text: &str| ChatElement::Prompt {
            text: text.into(),
            resumed_session: None,
            purpose: PromptPurpose::Reprompt,
            author: Some(author),
        };
        [
            prompt(PromptAuthor::Engine, "fix the label"),
            ChatElement::AgentText {
                text: "fixed".into(),
            },
            prompt(PromptAuthor::Conductor, "try again"),
            prompt(PromptAuthor::User, "use main"),
        ]
        .into_iter()
        .enumerate()
        .flat_map(|(index, element)| {
            use base64::Engine as _;
            conversation_projection::transcript_entries(&narsor::api::ConversationEntryDto {
                entry_number: index as u64 + 1,
                timestamp: chrono::Utc::now(),
                source: narsor::api::ConversationEntrySource::Narsor,
                raw_base64: base64::engine::general_purpose::STANDARD.encode("{}"),
                elements: vec![element],
                subagent: None,
            })
        })
        .collect()
    }

    /// The prompts of three authors drawn in *Conversation* and in
    /// *Progress*, with or without colour.
    fn prompts_in_both_tabs(no_color: bool) -> [Buffer; 2] {
        let styles = Styles::new(no_color);
        let mut tab = conversation_tab(prompts_of_three_authors());
        let conversation = draw_conversation_at(100, 30, &mut tab, &styles, false, false);
        let mut app = recorded_app(prompts_of_three_authors());
        let progress = render_at(&mut app, &styles, 160, 50);
        [conversation, progress]
    }

    /// The foreground and whether it is bold, of the first cell of `needle`.
    fn header_look(buffer: &Buffer, needle: &str) -> (Color, bool) {
        let y = row_of(buffer, needle);
        let row = &rows(buffer)[y];
        let x = row[..row.find(needle).unwrap()].chars().count() as u16;
        (buffer[(x, y as u16)].fg, bold_at(buffer, x, y as u16))
    }

    #[test]
    fn a_prompt_header_has_the_colour_of_its_author_in_both_tabs() {
        for buffer in prompts_in_both_tabs(false) {
            let text = screen(&buffer);
            assert_eq!(
                header_look(&buffer, "NARSOR · sent"),
                (Color::Magenta, true),
                "{text}"
            );
            assert_eq!(
                header_look(&buffer, "CONDUCTOR · sent").0,
                Color::Indexed(130),
                "{text}"
            );
            assert_eq!(header_look(&buffer, "USER · sent").0, Color::Cyan, "{text}");
            assert_eq!(header_look(&buffer, "AGENT").0, Color::Green, "{text}");
            assert!(!text.contains("USER · Narsor"), "{text}");
            assert!(!text.contains("USER · Conductor"), "{text}");
        }
    }

    #[test]
    fn without_colour_the_prompt_authors_differ_by_their_label() {
        for buffer in prompts_in_both_tabs(true) {
            let text = screen(&buffer);
            for label in ["NARSOR · sent", "CONDUCTOR · sent", "USER · sent"] {
                assert_eq!(
                    header_look(&buffer, label).0,
                    Color::Reset,
                    "{label}: {text}"
                );
            }
        }
    }

    /// A recording with three subagents (one in the background, one denied a
    /// tool) and a third: *Conversation* shows one collapsed group for each, named and
    /// counted, and the main thread outside them.
    #[test]
    fn the_conversation_tab_folds_each_subagent_of_a_recording_into_one_group() {
        let mut tab = conversation_tab(recorded_claude_entries("subagent_denial.ndjson"));
        let headers: Vec<String> = tab
            .transcript()
            .logical_lines()
            .into_iter()
            .filter(|line| line.header && line.text.starts_with("▸ "))
            .map(|line| line.text)
            .collect();
        assert_eq!(headers.len(), 3, "{headers:#?}");
        assert!(headers[0].contains("Index the notes"), "{headers:#?}");
        assert!(headers[1].contains("Check the build"), "{headers:#?}");
        assert!(headers[1].contains("errors: 1"), "{headers:#?}");

        let drawn = screen(&draw_conversation_at(
            100,
            30,
            &mut tab,
            &Styles::new(false),
            false,
            true,
        ));
        assert!(drawn.contains("▸ Check the build · "), "{drawn}");
    }

    /// U6: *Conversation* over every real recording shows model elements only —
    /// no card is raw or unclassified — and draws without a panic.
    #[test]
    fn the_conversation_tab_of_a_real_claude_recording_has_no_raw_or_unclassified_card() {
        let recordings = [
            "ask_user_question.ndjson",
            "max_turns.ndjson",
            "plan_mode.ndjson",
            "schema_awaiting.ndjson",
            "schema_done.ndjson",
            "schema_mismatch.ndjson",
            "schema_plan_fresh.ndjson",
            "schema_plan_resume.ndjson",
            "schema_resume.ndjson",
            "thinking.ndjson",
            "tool_error.ndjson",
            "tools.ndjson",
        ];
        for name in recordings {
            let mut tab = conversation_tab(recorded_claude_entries(name));
            let lines: Vec<String> = tab
                .transcript()
                .logical_lines()
                .into_iter()
                .map(|line| line.text)
                .collect();
            for label in [" · raw · ", " · unclassified · "] {
                assert!(
                    !lines.iter().any(|line| line.contains(label)),
                    "{name} has a{label}card: {lines:#?}"
                );
            }
            let drawn = screen(&draw_conversation_at(
                120,
                40,
                &mut tab,
                &Styles::new(false),
                false,
                true,
            ));
            assert!(!drawn.trim().is_empty(), "{name}");
        }

        let tools: Vec<String> = conversation_tab(recorded_claude_entries("tools.ndjson"))
            .transcript()
            .logical_lines()
            .into_iter()
            .map(|line| line.text)
            .collect();
        assert!(
            tools.iter().any(|line| line.contains("Skill hello")),
            "AE1: the skill call names the skill: {tools:#?}"
        );
    }

    /// *Conversation*: the bar is cyan with the keys in the tab, grey without
    /// them, in the same cells.
    #[test]
    fn the_conversation_tab_bar_follows_the_focus() {
        let mut tab = conversation_tab(three_entries());
        let focused = draw_conversation(&mut tab, &Styles::new(false), false, true);
        assert_eq!(bar_of(&focused, "line 3"), ("│".to_string(), Color::Cyan));
        assert_eq!(bar_of(&focused, "line 2").0, " ");

        let unfocused = draw_conversation(&mut tab, &Styles::new(false), false, false);
        assert_eq!(spot(&unfocused, "line 3"), spot(&focused, "line 3"));
        assert_eq!(
            bar_of(&unfocused, "line 3"),
            ("│".to_string(), Color::DarkGray)
        );
    }

    /// A wrapped entry has the bar beside every row of its text, and a
    /// stale tab greys the text but not the bar.
    #[test]
    fn a_wrapped_entry_has_the_bar_on_every_row_and_stale_keeps_its_colour() {
        let long = "word ".repeat(30);
        let mut tab = conversation_tab(vec![entry("1", &["short"]), entry("2", &[long.trim()])]);
        let buffer = draw_conversation(&mut tab, &Styles::new(false), false, true);
        let (first, x) = spot(&buffer, "word word");
        let wrapped: Vec<u16> = (first..buffer.area.height)
            .take_while(|&y| cell_at(&buffer, x, y).0 != " ")
            .collect();
        assert_eq!(wrapped.len(), 3, "{}", screen(&buffer));
        for &y in &wrapped {
            assert_eq!(
                cell_at(&buffer, bar_position(&buffer, "word word").0, y),
                ("│".to_string(), Color::Cyan),
                "{}",
                screen(&buffer)
            );
        }
        assert_eq!(bar_of(&buffer, "short").0, " ");

        let stale = draw_conversation(&mut tab, &Styles::new(false), true, true);
        assert_eq!(
            cell_at(&stale, bar_position(&stale, "word word").0, first),
            ("│".to_string(), Color::Cyan)
        );
        assert_eq!(
            cell_at(&stale, x, first).1,
            Color::DarkGray,
            "the text is grey"
        );
    }

    #[test]
    fn expanded_multiline_entry_remains_readable_at_narrow_width() {
        let narrow_entry =
            entry("1", &["first line remains visible when wrapped"]).with_details(vec![
                narsor::tui::transcript::TranscriptDetailLine::new(
                    "second line remains visible when wrapped",
                    narsor::tui::transcript::TranscriptPresentation::Operator,
                ),
            ]);
        let mut tab = conversation_tab(vec![narrow_entry]);
        let id = tab.transcript().selected_entry().cloned().unwrap();
        tab.transcript_mut().toggle_expanded(&id);

        let buffer = draw_conversation_at(20, 12, &mut tab, &Styles::new(false), false, true);
        let text = screen(&buffer);
        assert!(text.contains("first line"), "{text}");
        assert!(text.contains("second line"), "{text}");
        assert!(
            text.contains("⌄"),
            "expanded marker remains visible: {text}"
        );
        assert_eq!(
            cell_at(&buffer, 0, row_of(&buffer, "first") as u16),
            ("│".into(), Color::Cyan)
        );
    }

    #[test]
    fn expanded_group_keeps_its_selection_rail_and_event_text_at_narrow_width() {
        let hook = |id: &str, event: &str, phase: &str| {
            entry(id, &[event])
                .with_header("SYSTEM · Harness · 2026-10-13 12:00:00")
                .with_presentation(narsor::tui::transcript::TranscriptPresentation::System)
                .with_operation_grouping(
                    Some("session"),
                    Some("SessionStart"),
                    Some(phase),
                    Some(id),
                )
        };
        let mut tab = conversation_tab(vec![
            hook("1", "hook_started", "started"),
            hook("2", "hook_response", "completed"),
        ]);
        let id = tab.transcript().selected_entry().cloned().unwrap();
        tab.transcript_mut().toggle_expanded(&id);

        let buffer = draw_conversation_at(30, 12, &mut tab, &Styles::new(false), false, true);
        let text = screen(&buffer);
        assert!(text.contains("⌄ SYSTEM"), "{text}");
        assert!(text.contains("Hooks · SessionStart"), "{text}");
        assert!(text.contains("hook_started"), "{text}");
        assert_eq!(
            bar_of(&buffer, "Hooks · SessionStart"),
            ("│".into(), Color::Cyan)
        );
    }

    /// *Events*: the selected event has the bar in the first column of
    /// the tab, no `▸` and no reverse video anywhere.
    #[test]
    fn the_selected_event_has_the_bar_and_no_reverse_video() {
        let mut app = running_app();
        for _ in 0..2 {
            press(&mut app, KeyCode::Char(']'));
        }
        app.on_detail_read(
            "a",
            1,
            DetailRead::Events {
                after: 0,
                result: Ok(ExecutionEventsResponse::Available {
                    events: execution_events(4),
                    has_more: false,
                    source: narsor_engine::controller_protocol::ExecutionEventsSource::Runner,
                }),
            },
        );
        for (no_color, colour) in [(false, Color::Cyan), (true, Color::Reset)] {
            let buffer = render(&mut app, &Styles::new(no_color));
            let screen = screen(&buffer);
            assert!(!below_the_frame_title(&buffer).contains('▸'), "{screen}");
            let x = content_column(&buffer);
            let rows = event_rows(&buffer);
            assert_eq!(rows.len(), 4, "{screen}");
            for &y in &rows {
                assert!(none_reversed(row_cells(&buffer, y, x..x + 40)), "{screen}");
            }
            let bars: Vec<u16> = rows
                .iter()
                .copied()
                .filter(|&y| cell_at(&buffer, x, y).0 != " ")
                .collect();
            assert_eq!(bars.len(), 1, "one selected event:\n{screen}");
            assert_eq!(cell_at(&buffer, x, bars[0]), ("│".to_string(), colour));
            assert_eq!(cell_at(&buffer, x + 1, bars[0]).0, " ");
            if no_color {
                assert!(bold_at(&buffer, x, bars[0]));
            }
        }
        press(&mut app, KeyCode::Esc);
        let unfocused = render(&mut app, &Styles::new(false));
        let x = content_column(&unfocused);
        let bars: Vec<(String, Color)> = event_rows(&unfocused)
            .into_iter()
            .map(|y| cell_at(&unfocused, x, y))
            .filter(|(symbol, _)| symbol != " ")
            .collect();
        assert_eq!(bars, vec![("│".to_string(), Color::DarkGray)]);
    }

    /// The rows of the screen that list an event.
    fn event_rows(buffer: &Buffer) -> Vec<u16> {
        (0..buffer.area.height)
            .filter(|&y| rows(buffer)[usize::from(y)].contains("state_entered"))
            .collect()
    }

    /// The first column of the details' content: where the tab bar starts.
    fn content_column(buffer: &Buffer) -> u16 {
        spot(buffer, "Conversation").1 - 1
    }

    /// A read of `review`'s conversation from `source`, written three
    /// minutes ago when it is the record.
    fn read_from(
        source: narsor_engine::controller_protocol::ExecutionEventsSource,
        entries: Vec<TranscriptEntry>,
    ) -> AttemptRead {
        let next_entry = entries.len() as u64;
        let record = source == narsor_engine::controller_protocol::ExecutionEventsSource::Storage;
        AttemptRead {
            entries,
            next_entry,
            closed: false,
            truncated_tail: false,
            complete: true,
            no_record: false,
            source,
            recorded_at: record
                .then(|| chrono::Utc::now() - chrono::Duration::seconds(3 * 60 + 10)),
        }
    }

    /// *Conversation* of `review`, its one attempt read as `read`.
    fn conversation_of(read: AttemptRead) -> Conversation {
        let mut review = position("review", PositionStatus::InProgress);
        review.conversation = ConversationState::Recorded;
        let mut attempts = Attempts::default();
        attempts.apply("act-review", 1, 0, Ok(read));
        let mut conversation = Conversation::new("a");
        conversation.rebuild(&[review], &attempts);
        conversation
    }

    /// AE5: read from the record, *Conversation* and the step's conversation say
    /// so with the record's age — in words, so without colour too — and a
    /// page of the live runner has no badge.
    #[test]
    fn a_conversation_read_from_the_record_has_a_badge_with_its_age() {
        use narsor_engine::controller_protocol::ExecutionEventsSource::{Runner, Storage};
        for no_color in [false, true] {
            let styles = Styles::new(no_color);
            let mut record = conversation_of(read_from(Storage, three_entries()));
            let text = screen(&draw_conversation(&mut record, &styles, false, true));
            assert!(text.contains("record from 3 min ago"), "{text}");
            assert!(text.contains("line 3"), "{text}");
            let mut live = conversation_of(read_from(Runner, three_entries()));
            let text = screen(&draw_conversation(&mut live, &styles, false, true));
            assert!(!text.contains("record"), "{text}");

            let mut app = recorded_app(three_entries());
            app.on_detail_read(
                "a",
                1,
                DetailRead::Attempt {
                    attempt_id: "act-review".into(),
                    from: 3,
                    result: Ok(read_from(Storage, Vec::new())),
                },
            );
            press(&mut app, KeyCode::Enter);
            let text = screen(&render(&mut app, &styles));
            assert!(text.contains("record from 3 min ago"), "{text}");
            assert!(text.contains("line 3"), "the entries stay: {text}");
        }
    }

    #[test]
    fn a_task_waiting_for_the_usage_limit_shows_why_in_the_row_and_the_details() {
        use crate::task_app_support::{at, usage_limit, usage_waiting};
        let resumes_at = at() + chrono::Duration::minutes(195);
        let clock = resumes_at
            .with_timezone(&chrono::Local)
            .format("%H:%M")
            .to_string();
        let cases = [
            (
                usage_limit("claude-code", resumes_at),
                Some((
                    format!("usage limit · {clock}"),
                    format!("usage limit of claude-code — resumes at {clock}"),
                )),
            ),
            (serde_json::json!({ "kind": "credit_exhausted" }), None),
        ];
        for (reason, shown) in cases {
            let mut app = app();
            let waiting = with_controller(usage_waiting("a", 1, reason));
            app.load(listing(vec![titled(waiting, "NAR-1")], "c"));
            let buffer = render(&mut app, &Styles::new(false));
            let text = screen(&buffer);
            assert!(text.contains("‖ paused"), "{text}");
            let list: Vec<String> = rows(&buffer)
                .iter()
                .map(|row| row.chars().take(28).collect())
                .collect();
            match &shown {
                Some((row, notice)) => {
                    assert!(
                        list.iter().any(|line| line.contains(row.as_str())),
                        "{text}"
                    );
                    assert!(text.contains(notice.as_str()), "{text}");
                }
                None => assert!(!text.contains("usage limit"), "{text}"),
            }
            app.detail_mut()
                .set_tab(narsor::tui::task_app::DetailTab::Info);
            let info = screen(&render(&mut app, &Styles::new(false)));
            assert_eq!(info.contains("pause reason"), shown.is_some(), "{info}");
        }
    }

    /// The details of an interrupted task say what it waits for; the row
    /// is marked only when its owner has to act, and stays where it was.
    #[test]
    fn an_interrupted_task_says_what_it_waits_for() {
        use crate::task_app_support::{exhausted, interrupted};
        use narsor_engine::orchestration::RunnerState;
        let cases = [
            (
                interrupted("b", RunnerState::Running, 2, true),
                "automatic resume, attempt 2/5",
                false,
            ),
            (
                exhausted(
                    interrupted("b", RunnerState::Running, 6, false),
                    "could not resume automatically: pod evicted",
                ),
                "automatic resume failed: pod evicted, start again (key .)",
                true,
            ),
            (
                interrupted("b", RunnerState::PauseRequested, 0, false),
                "lost while pausing, waits for you (key .)",
                true,
            ),
        ];
        for (lost, words, marked) in cases {
            for no_color in [false, true] {
                let mut app = app();
                let first = titled(queued("a", 1), "NAR-1");
                let third = titled(queued("c", 3), "NAR-3");
                let mut lost = titled(lost.clone(), "NAR-2");
                lost.rank = 2;
                app.load(listing(vec![first, lost, third], "c"));
                press(&mut app, KeyCode::Down);
                assert_eq!(app.list().selected_id(), Some("b"));
                let buffer = render(&mut app, &Styles::new(no_color));
                let text = screen(&buffer);
                assert!(text.contains(words), "{text}");
                // The list is the first 28 columns.
                let all_rows = rows(&buffer);
                let index = all_rows
                    .iter()
                    .position(|row| row.chars().take(28).collect::<String>().contains("NAR-2"))
                    .expect("the title row");
                let row = all_rows[index - 1].chars().take(28).collect::<String>();
                assert_eq!(row.contains("! "), marked, "{row}");
                let order: Vec<&str> = app
                    .list()
                    .tasks()
                    .iter()
                    .map(|task| task.task_id.as_str())
                    .collect();
                assert_eq!(order, ["a", "b", "c"]);
            }
        }
    }

    /// A narrow terminal shortens the badge to the age.
    #[test]
    fn a_narrow_conversation_shortens_the_badge() {
        use narsor_engine::controller_protocol::ExecutionEventsSource::Storage;
        let mut record = conversation_of(read_from(Storage, three_entries()));
        let buffer = draw(14, 6, |frame| {
            conversation::render(
                frame,
                frame.area(),
                &Styles::new(true),
                &mut record,
                false,
                true,
                narsor::tui::task_app::tabs::activity::Glyphs {
                    moving: "⠋",
                    still: "⠿",
                },
            );
        });
        assert!(
            screen(&buffer).contains("record · 3 min"),
            "{}",
            screen(&buffer)
        );
    }

    /// An empty record and an unreadable one say so in their own words.
    #[test]
    fn an_empty_or_unreadable_record_says_so() {
        use narsor::api::ClientError;
        use narsor::tui::task_app::tabs::conversation::ReadFailure;
        use narsor_engine::controller_protocol::ExecutionEventsSource::Storage;
        let mut empty = conversation_of(read_from(Storage, Vec::new()));
        let text = screen(&draw_conversation(
            &mut empty,
            &Styles::new(false),
            false,
            true,
        ));
        assert!(text.contains("no recorded conversation"), "{text}");

        let error = ClientError::Refused {
            code: "conversation_record_unreadable".to_string(),
            message: "the conversation record could not be read: permission denied".to_string(),
        };
        let mut review = position("review", PositionStatus::InProgress);
        review.conversation = ConversationState::Recorded;
        let mut attempts = Attempts::default();
        attempts.apply(
            "act-review",
            1,
            0,
            Err(ReadFailure::of(&error, "ignored".to_string())),
        );
        let mut unreadable = Conversation::new("a");
        unreadable.rebuild(&[review], &attempts);
        let text = screen(&draw_conversation(
            &mut unreadable,
            &Styles::new(false),
            false,
            true,
        ));
        assert!(
            text.contains("could not read the record: permission denied"),
            "{text}"
        );
    }

    // -- Ticket and title in the header and in Info -----------------------

    /// A running task with `ticket` and `title`, its id starting `6a7ceacf`.
    fn labelled_app(ticket: Option<&str>, title: Option<&str>) -> TaskApp {
        let mut app = app();
        let mut running = with_runner(
            with_controller(task("a", "running", 1)),
            ExecutionStatus::Running,
            "review",
        );
        running.task_id = narsor_engine::domain::TaskId::parse("6a7ceacfdc604d52").unwrap();
        running.ticket = ticket.map(str::to_string);
        running.title = title.map(str::to_string);
        app.load(listing(vec![offered(running)], "c"));
        app.list_mut().select("6a7ceacfdc604d52");
        press(&mut app, KeyCode::Enter);
        app
    }

    /// The top edge of the details frame: the first row that has the `╭`
    /// of the frame at its left edge of the panel.
    fn edge_row(rows: &[String]) -> &String {
        rows.iter()
            .find(|row| row.contains("6a7ceacf") || row.contains('╭') && row.contains("NAR-12"))
            .unwrap_or_else(|| panic!("no edge row in {rows:#?}"))
    }

    #[test]
    fn the_edge_shows_ticket_and_title_on_the_left_and_the_short_id_on_the_right() {
        let mut app = labelled_app(Some("NAR-12"), Some("Zmiana API zamówień"));
        let rows = rows(&render(&mut app, &Styles::new(false)));
        let row = edge_row(&rows);
        assert!(
            row.contains("NAR-12") && row.contains("Zmiana API zamówień"),
            "{row}"
        );
        assert!(row.contains("6a7ceacfdc6"), "{row}");
        assert!(!row.contains("6a7ceacfdc60"), "only 11 characters: {row}");
        assert!(row.find("NAR-12").unwrap() < row.find("Zmiana").unwrap());
        assert!(row.find("Zmiana").unwrap() < row.find("6a7ceacf").unwrap());
        assert!(row.contains('╭') && row.contains('╮'), "{row}");
        assert!(
            !rows
                .iter()
                .skip(1)
                .any(|row| row.contains("╭─") && row.contains("╮")),
            "no label frames inside the panel: {rows:#?}"
        );
    }

    #[test]
    fn without_colour_the_pills_are_bracketed_and_with_colour_they_use_the_caps() {
        let mut app = labelled_app(Some("NAR-12"), Some("Zmiana API"));
        let plain = rows(&render(&mut app, &Styles::new(true)));
        let row = edge_row(&plain);
        assert!(row.contains("┤ NAR-12 ├"), "{row}");
        assert!(
            !row.contains('\u{e0b6}') && !row.contains('\u{e0b4}'),
            "{row}"
        );

        let coloured = rows(&render(&mut app, &Styles::new(false)));
        let row = edge_row(&coloured);
        assert!(
            row.contains('\u{e0b6}') && row.contains('\u{e0b4}'),
            "{row}"
        );
        assert!(!row.contains('┤'), "{row}");
    }

    #[test]
    fn the_pill_text_is_dark_on_the_frame_colour() {
        let mut app = labelled_app(Some("NAR-12"), None);
        let buffer = render(&mut app, &Styles::new(false));
        let screen_rows = rows(&buffer);
        let y = screen_rows
            .iter()
            .position(|row| row.contains("NAR-12"))
            .unwrap();
        let x = screen_rows[y].chars().position(|c| c == 'N').unwrap();
        let cell = &buffer[(u16::try_from(x).unwrap(), u16::try_from(y).unwrap())];
        assert_eq!(cell.fg, ratatui::style::Color::Rgb(0, 0, 0));
        assert_eq!(cell.bg, ratatui::style::Color::Cyan);
    }

    #[test]
    fn a_task_with_only_a_ticket_or_only_a_title_shows_just_that() {
        let mut ticket_only = labelled_app(Some("NAR-12"), None);
        let rows_text = rows(&render(&mut ticket_only, &Styles::new(true)));
        let row = edge_row(&rows_text);
        assert!(
            row.contains("┤ NAR-12 ├") && row.contains("6a7ceacf"),
            "{row}"
        );

        let mut title_only = labelled_app(None, Some("Zmiana API"));
        let rows_text = rows(&render(&mut title_only, &Styles::new(true)));
        let row = edge_row(&rows_text);
        assert!(
            row.contains("┤ Zmiana API ├") && row.contains("6a7ceacf"),
            "{row}"
        );
        assert!(!row.contains("NAR-12"), "{row}");
    }

    #[test]
    fn a_task_without_ticket_and_title_shows_its_id_on_the_edge() {
        let mut app = labelled_app(None, None);
        let rows = rows(&render(&mut app, &Styles::new(false)));
        let row = edge_row(&rows);
        assert!(row.contains("6a7ceacfdc604d52"), "{row}");
        assert!(!row.contains("┤"), "no empty pills: {row}");
    }

    #[test]
    fn a_long_title_is_cut_with_an_ellipsis_and_the_id_stays_whole_at_60_columns() {
        let title = "Przebudowa obsługi zamówień hurtowych wraz z migracją danych klientów";
        let mut app = labelled_app(Some("NAR-12"), Some(title));
        let buffer = render_at(&mut app, &Styles::new(false), 60, 24);
        let rows = rows(&buffer);
        let row = edge_row(&rows);
        assert!(row.contains("NAR-12") && row.contains("6a7ceacf"), "{row}");
        assert!(row.contains('…'), "{row}");
        assert!(!row.contains("klientów"), "{row}");
        let screen_text = screen(&buffer);
        assert!(
            screen_text.contains("Progress") && screen_text.contains("Info"),
            "{screen_text}"
        );
    }

    /// The edge of a task with `ticket` and `title` on a frame `width` wide,
    /// without colour (pills 4 cells wider than their text).
    fn edge_of(
        ticket: Option<&str>,
        title: Option<&str>,
        width: u16,
    ) -> narsor::tui::style::PanelEdge {
        let mut summary = task("a", "running", 1);
        summary.task_id = narsor_engine::domain::TaskId::parse("6a7ceacfdc604d52").unwrap();
        summary.ticket = ticket.map(str::to_string);
        summary.title = title.map(str::to_string);
        narsor::tui::task_app::detail::edge_layout(&summary, width, 4, false, None)
    }

    /// Cells the edge takes: corners, pills, the gaps and one cell of line.
    fn edge_width(edge: &narsor::tui::style::PanelEdge) -> usize {
        let pills: Vec<&String> = edge.left.iter().chain(edge.right.iter()).collect();
        2 + pills
            .iter()
            .map(|text| text.chars().count() + 4)
            .sum::<usize>()
            + edge.left.len().saturating_sub(1)
            + edge.plain.as_ref().map_or(0, |text| text.chars().count())
    }

    #[test]
    fn the_list_row_and_the_edge_show_the_same_title() {
        let mut summary = titled(task("a", "running", 1), "Task description");
        summary.title = Some("Zmiana API zamówień".into());
        let edge = narsor::tui::task_app::detail::edge_layout(&summary, 200, 4, false, None);
        let mut app = app();
        app.load(listing(vec![summary], "c"));
        let row = app.list().rows().remove(0).title;
        assert_eq!(edge.left, vec![row]);
    }

    #[test]
    fn the_edge_cuts_the_title_first_then_the_ticket_then_drops_the_pills() {
        let title = "Przebudowa obsługi zamówień hurtowych";
        for width in [20u16, 30, 40, 60, 100, 200] {
            let edge = edge_of(Some("NAR-12345-LONG"), Some(title), width);
            assert_eq!(
                edge.right.as_deref(),
                Some("6a7ceacfdc6"),
                "id whole at {width}"
            );
            assert!(
                edge_width(&edge) < usize::from(width) || width < 16,
                "{width}: {edge:?}"
            );
        }
        let wide = edge_of(Some("NAR-12345-LONG"), Some(title), 60);
        assert_eq!(wide.left[0], "NAR-12345-LONG");
        assert!(wide.left[1].ends_with('…'), "{wide:?}");

        let narrow = edge_of(Some("NAR-12345-LONG"), Some(title), 30);
        assert!(
            narrow
                .left
                .get(1)
                .is_none_or(|title| title.chars().count() <= 2),
            "{narrow:?}"
        );
        assert!(narrow.left.is_empty() || narrow.left[0].chars().count() <= 14);

        let tiny = edge_of(Some("NAR-12345-LONG"), Some(title), 20);
        assert!(tiny.left.is_empty(), "{tiny:?}");

        let roomy = edge_of(Some("NAR-12"), Some("Zmiana"), 200);
        assert_eq!(roomy.left, vec!["NAR-12".to_string(), "Zmiana".to_string()]);
    }

    /// The edge of a task whose id is `id`, titled `title`, `width` wide.
    fn edge_of_id(id: &str, title: &str, width: u16) -> narsor::tui::style::PanelEdge {
        let mut summary = task("a", "running", 1);
        summary.task_id = narsor_engine::domain::TaskId::parse(id).unwrap();
        summary.title = Some(title.to_string());
        narsor::tui::task_app::detail::edge_layout(&summary, width, 4, false, None)
    }

    #[test]
    fn a_task_id_shorter_than_eleven_characters_is_shown_whole_and_an_eleven_character_one_is_unchanged(
    ) {
        let short = edge_of_id("task-12", "Zmiana", 80);
        assert_eq!(short.right.as_deref(), Some("task-12"));
        let exact = edge_of_id("task-123456", "Zmiana", 80);
        assert_eq!(exact.right.as_deref(), Some("task-123456"));
        let long = edge_of_id("task-1234567890abcdef", "Zmiana", 80);
        assert_eq!(long.right.as_deref(), Some("task-123456"));
    }

    /// The longer id takes three cells from the title: a title that fits the
    /// old eight-character edge is cut by the eleven-character one.
    #[test]
    fn the_longer_id_leaves_the_title_three_cells_less() {
        let title = "Przebudowa obsługi zamówień hurtowych";
        let full = title.chars().count();
        // Corners 2, id pill 11 + 4, pills of the title 4, one cell of line.
        let width = u16::try_from(2 + 11 + 4 + 4 + 1 + full).unwrap();
        let fits = edge_of_id("task-1234567890abcdef", title, width);
        assert_eq!(
            fits.left.last().map(String::as_str),
            Some(title),
            "{fits:?}"
        );
        let cut = edge_of_id("task-1234567890abcdef", title, width - 1);
        assert_ne!(cut.left.last().map(String::as_str), Some(title), "{cut:?}");
    }

    #[test]
    fn the_title_row_appears_only_when_the_edge_cuts_the_title() {
        let title = "Przebudowa obsługi zamówień hurtowych";
        let mut summary = task("a", "running", 1);
        summary.task_id = narsor_engine::domain::TaskId::parse("task-1234567890abcdef").unwrap();
        summary.title = Some(title.to_string());
        let wide = narsor::tui::task_app::detail::edge_layout(&summary, 120, 4, false, None);
        assert!(!narsor::tui::task_app::detail::title_is_cut(
            &summary, &wide
        ));
        let narrow = narsor::tui::task_app::detail::edge_layout(&summary, 40, 4, false, None);
        assert!(narsor::tui::task_app::detail::title_is_cut(
            &summary, &narrow
        ));
    }

    #[test]
    fn wide_characters_are_counted_in_cells_when_the_edge_is_cut() {
        let edge = edge_of(None, Some("変更注文変更注文変更注文変更注文"), 30);
        assert!(edge_width(&edge) <= 30 + 8, "{edge:?}");
        let cells: usize = edge
            .left
            .iter()
            .map(|text| ratatui::text::Span::raw(text.as_str()).width() + 4)
            .sum();
        assert!(cells + 2 + 12 < 30, "{edge:?}");
    }

    #[test]
    fn a_blank_ticket_or_title_counts_as_none() {
        let mut app = labelled_app(Some("   "), Some("\n"));
        let rows = rows(&render(&mut app, &Styles::new(true)));
        let row = edge_row(&rows);
        assert!(row.contains("6a7ceacfdc604d52"), "{row}");
    }

    #[test]
    fn the_edge_frees_the_rows_of_the_old_label_block() {
        let mut app = labelled_app(Some("NAR-12"), Some("Zmiana API"));
        let rows = rows(&render_at(&mut app, &Styles::new(false), 60, 20));
        let none = {
            let mut app = labelled_app(None, None);
            self::rows(&render_at(&mut app, &Styles::new(false), 60, 20))
        };
        let tabs = |rows: &[String]| {
            rows.iter()
                .position(|row| row.contains("Progress"))
                .unwrap()
        };
        assert_eq!(tabs(&rows), tabs(&none));
    }

    #[test]
    fn a_loading_task_keeps_its_marker_after_a_cut_title() {
        let mut summary = task("a", "running", 1);
        summary.task_id = narsor_engine::domain::TaskId::parse("6a7ceacfdc604d52").unwrap();
        summary.title = Some("Przebudowa obsługi zamówień hurtowych".to_string());
        let edge = narsor::tui::task_app::detail::edge_layout(&summary, 30, 4, true, Some("⠋"));
        assert_eq!(edge.tail.as_deref(), Some("⠋"));
        assert!(edge.left[0].ends_with('…'), "{edge:?}");
    }

    #[test]
    fn switching_to_a_task_without_a_ticket_leaves_no_old_pills() {
        let mut with = labelled_app(Some("NAR-12"), Some("Zmiana API"));
        let _ = render(&mut with, &Styles::new(true));
        let mut without = labelled_app(None, None);
        let rows = rows(&render(&mut without, &Styles::new(true)));
        assert!(
            !rows
                .iter()
                .any(|row| row.contains("┤ NAR-12") || row.contains("┤ Zmiana")),
            "{rows:#?}"
        );
    }

    #[test]
    fn wide_characters_in_the_title_keep_the_frame_aligned() {
        let mut ascii = labelled_app(Some("NAR-12"), Some("Zmiana"));
        let ascii_rows = rows(&render_at(&mut ascii, &Styles::new(true), 60, 24));
        let mut wide = labelled_app(
            Some("NAR-12"),
            Some("変更 注文 API 🚀 の修正を行う長いタイトル"),
        );
        let wide_rows = rows(&render_at(&mut wide, &Styles::new(true), 60, 24));
        let corner = |rows: &[String]| {
            let row = edge_row(rows);
            (
                row.contains("6a7ceacf"),
                row.chars().rev().position(|c| c == '╮'),
            )
        };
        assert!(corner(&wide_rows).0);
        assert_eq!(corner(&wide_rows).1, corner(&ascii_rows).1);
    }

    #[test]
    fn info_lists_the_ticket_and_title_only_when_there_are_any() {
        let mut with = labelled_app(Some("NAR-12"), Some("Zmiana API"));
        for _ in 0..5 {
            press(&mut with, KeyCode::Char(']'));
        }
        let info = screen(&render(&mut with, &Styles::new(false)));
        assert!(info.contains("ticket") && info.contains("NAR-12"), "{info}");
        assert!(info.contains("Zmiana API"), "{info}");

        let mut without = labelled_app(None, None);
        for _ in 0..5 {
            press(&mut without, KeyCode::Char(']'));
        }
        let info = screen(&render(&mut without, &Styles::new(false)));
        assert!(!info.contains("ticket"), "{info}");
    }
}

/// U10: the panel "Waiting for you" drawn at the bottom of the details.
mod task_app_waiting_render {
    use super::*;

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use narsor::api::ApiClient;
    use narsor::tui::task_app::detail::DetailRead;
    use narsor::tui::task_app::{layout, TaskApp};
    use narsor_engine::domain::ExecutionStatus;
    use narsor_engine::orchestration::AttentionKind;
    use serde_json::json;

    use crate::task_app_support::{
        listing, position, task, timeline, titled, waiting_on, with_controller, with_pending,
        with_runner,
    };

    fn press(app: &mut TaskApp, code: KeyCode) {
        app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
    }

    fn type_text(app: &mut TaskApp, text: &str) {
        for character in text.chars() {
            app.on_key(KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE));
        }
    }

    fn running() -> narsor_engine::controller_protocol::TaskSummary {
        with_runner(
            with_controller(task("a", "running", 1)),
            ExecutionStatus::InputNeeded,
            "review_scope",
        )
    }

    fn gate() -> serde_json::Value {
        json!({
            "execution_id": "exec-1",
            "state_id": "review_scope",
            "action_execution_id": "act-7",
            "instruction": "Czy zakres zmian obejmuje też migrację danych?",
            "fields": [{ "name": "comment", "type": "text", "required": true }],
            "outputs": [
                { "label": "approved" },
                { "label": "revise", "description": "Zakres wymaga poprawy. Agent planu wznowi swoją sesję.", "resume_comment_field": "comment" },
                { "label": "reject" }
            ],
            "resume_targets": { "revise": { "action_execution_id": "act-plan", "harness": "claude", "session_id": "s1" } },
            "episode": "ep-1",
            "requested_at": "2026-10-09T11:54:00Z"
        })
    }

    fn problem() -> serde_json::Value {
        json!({
            "execution_id": "exec-1",
            "state_id": "implement",
            "action_execution_id": "act-9",
            "instruction": "Krok nie dał etykiety",
            "outputs": [{ "label": "implemented", "description": "Funkcja gotowa." }],
            "continuation": "resolve_output",
            "problem": {
                "reason": "Odpowiedź agenta nie zawiera etykiety.",
                "answers": [],
                "requirements": [{ "label": "implemented", "variables": ["summary"] }],
                "analysis": { "label": "implemented", "variables": { "summary": "all units done" }, "rationale": "Testy przechodzą." }
            },
            "episode": "ep-p",
            "requested_at": "2026-10-09T11:54:00Z"
        })
    }

    /// The gate with six outputs, `out1` … `out6`, and a required comment.
    fn six_actions() -> serde_json::Value {
        let mut form = gate();
        form["outputs"] = (1..=6)
            .map(|index| json!({ "label": format!("out{index}") }))
            .collect();
        form["resume_targets"] = json!({});
        form
    }

    fn opened(task: narsor_engine::controller_protocol::TaskSummary) -> TaskApp {
        let mut app = TaskApp::new(
            ApiClient::new("127.0.0.1:9".parse().unwrap(), "token"),
            "local",
            None,
        );
        app.load(listing(vec![titled(task, "NAR-12")], "c"));
        // The step the output `revise` returns to is known from the timeline.
        app.on_detail_read(
            "a",
            1,
            DetailRead::Timeline(Ok(timeline(
                "a",
                vec![position(
                    "plan",
                    narsor_engine::engine::PositionStatus::Succeeded,
                )],
                None,
            ))),
        );
        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::Enter);
        app
    }

    fn draw_app(app: &mut TaskApp, width: u16, height: u16, no_color: bool) -> String {
        screen(&draw(width, height, |frame| {
            layout::render(frame, app, &Styles::new(no_color), Instant::now())
        }))
    }

    /// The answer panel stays visible through its background and focus mark.
    #[test]
    fn with_focus_in_the_panel_backgrounds_and_markers_replace_separator_rules() {
        let mut app = opened(with_pending(running(), gate()));
        assert!(app.panel_focused());
        let buffer = draw(120, 40, |frame| {
            layout::render(frame, &mut app, &Styles::new(false), Instant::now())
        });
        assert_frame(&buffer, layout::LIST_WIDTH, 119, ROUNDED, Color::Cyan);
        let heading = row_of(&buffer, "? Question · review_scope");
        let y = u16::try_from(heading).unwrap();
        assert_eq!(buffer[(layout::LIST_WIDTH + 1, y)].symbol(), "│");
        assert_eq!(
            buffer[(layout::LIST_WIDTH + 2, y)].bg,
            Color::Rgb(38, 40, 43)
        );
        let header_color = Color::Rgb(34, 48, 72);
        assert!(
            buffer.content.iter().all(|cell| cell.bg != header_color),
            "the header has no background of its own"
        );
        assert!(
            !rows(&buffer)[usize::from(y - 1)].contains('─'),
            "the panel has no separator rule:\n{}",
            screen(&buffer)
        );
    }

    #[test]
    fn focus_changes_the_global_hint_line_and_survives_without_colour() {
        let mut app = opened(with_pending(running(), gate()));
        let panel = draw_app(&mut app, 120, 40, false);
        assert_eq!(panel.lines().last().unwrap().trim(), "? help");

        press(&mut app, KeyCode::Tab);
        assert!(!app.panel_focused());
        let details = draw_app(&mut app, 120, 40, false);
        assert_eq!(details.lines().last().unwrap().trim(), "? help");

        press(&mut app, KeyCode::BackTab);
        let buffer = draw_buffer(&mut app, 120, 40, true);
        let heading = row_of(&buffer, "? Question · review_scope");
        let y = u16::try_from(heading).unwrap();
        let marker = &buffer[(layout::LIST_WIDTH + 1, y)];
        assert_eq!(marker.symbol(), "│");
        assert!(marker.modifier.contains(Modifier::BOLD));
        assert_eq!(marker.bg, Color::Reset);
        for row in y..y + 5 {
            assert_eq!(buffer[(layout::LIST_WIDTH + 1, row)].symbol(), "│");
        }
    }

    #[test]
    fn wide_the_panel_shows_context_actions_description_and_fields() {
        let mut app = opened(with_pending(running(), gate()));
        // The panel opens on the first entry; `revise` carries the description.
        press(&mut app, KeyCode::Down);
        let buffer = draw_buffer(&mut app, 120, 40, false);
        let screen = screen(&buffer);
        for expected in [
            "? Question · review_scope",
            "Czy zakres zmian obejmuje też migrację danych?",
            "Actions",
            "Description",
            "| 2 | revise",
            "↩ returns to the agent: plan",
            "Zakres wymaga poprawy.",
            "comment (required)",
        ] {
            assert!(
                screen.contains(expected),
                "{expected:?} is missing:\n{screen}"
            );
        }
        let list_row = screen
            .lines()
            .position(|row| row.contains("| 2 | revise"))
            .unwrap();
        let context_title = screen
            .lines()
            .position(|row| row.contains("? Question"))
            .unwrap();
        let context = screen
            .lines()
            .position(|row| row.contains("Czy zakres zmian"))
            .unwrap();
        let actions_title = screen
            .lines()
            .position(|row| row.contains("Actions"))
            .unwrap();
        let description_row = screen
            .lines()
            .position(|row| row.contains("↩ returns to the agent: plan"))
            .unwrap();
        assert!(
            context >= context_title + 2,
            "the context is spaced from its title:\n{screen}"
        );
        assert!(
            list_row > context + 1,
            "the actions are spaced from the context:\n{screen}"
        );
        assert!(screen.lines().nth(actions_title).unwrap().contains('│'));
        assert!(
            description_row <= list_row + 1,
            "the description sits beside the list:\n{screen}"
        );
        let tabs_row = row_of(&buffer, "Progress");
        let divider_y = u16::try_from(tabs_row - 1).unwrap();
        assert_eq!(buffer[(layout::LIST_WIDTH + 4, divider_y)].symbol(), "─");
        assert_eq!(
            buffer[(layout::LIST_WIDTH + 4, divider_y)].fg,
            Color::Cyan,
            "the rule takes the colour of the frame, which has the keys"
        );
    }

    /// A gate after an agent step, with the agent's reason and the values its
    /// choice required, as the engine writes them (KTD11).
    fn gate_after_agent(reason: &str) -> serde_json::Value {
        let mut form = gate();
        form["reason"] = json!(reason);
        form["required_values"] = json!([
            { "name": "plan_blocker", "kind": "variable", "value": "Brak decyzji o migracji." },
            { "name": "plan_doc", "kind": "artifact", "value": "docs/plan.md" }
        ]);
        form
    }

    fn approval(result: serde_json::Value) -> serde_json::Value {
        json!({
            "execution_id": "exec-1",
            "state_id": "doc_review",
            "action_execution_id": "act-7",
            "instruction": "Zatwierdź przegląd dokumentu",
            "outputs": [{ "label": "approved", "description": "Dokument przeszedł przegląd." }],
            "continuation": "approve_output",
            "approval": {
                "action_execution_id": "act-7",
                "result": result,
                "agent_session_id": "sess-1"
            },
            "episode": "ep-a",
            "requested_at": "2026-10-09T11:54:00Z"
        })
    }

    #[test]
    fn a_gate_after_an_agent_shows_its_reason_and_the_required_values() {
        let mut app = opened(with_pending(
            running(),
            gate_after_agent("Plan czeka na decyzję o migracji."),
        ));
        let screen = draw_app(&mut app, 120, 40, false);
        for expected in [
            "reason: Plan czeka na decyzję o migracji.",
            "plan_blocker: Brak decyzji o migracji.",
            "plan_doc: docs/plan.md",
        ] {
            assert!(
                screen.contains(expected),
                "{expected:?} is missing:\n{screen}"
            );
        }
    }

    #[test]
    fn a_gate_whose_agent_gave_no_reason_says_so() {
        // The engine writes the placeholder when the agent gave none (R3). One stored
        // by an earlier runner is shown as stored.
        let mut app = opened(with_pending(
            running(),
            gate_after_agent("brak uzasadnienia"),
        ));
        let screen = draw_app(&mut app, 120, 40, false);
        assert!(screen.contains("reason: brak uzasadnienia"), "{screen}");
    }

    #[test]
    fn an_escape_in_the_reason_never_reaches_the_terminal() {
        let pending = gate_after_agent("ok\u{1b}[31m czerwony\u{7}");
        let view: narsor_protocol::api::PendingHumanInputView =
            serde_json::from_value(pending.clone()).unwrap();
        let panel = narsor::tui::input_form::InputPanel::from_definition(
            &narsor_protocol::panel::define(&view, &|_| None),
            &|_| None,
        );
        assert!(
            panel
                .context()
                .iter()
                .all(|line| !line.text.chars().any(char::is_control)),
            "{:?}",
            panel.context()
        );

        let mut app = opened(with_pending(running(), pending));
        let screen = draw_app(&mut app, 120, 40, false);
        assert!(!screen.contains('\u{1b}'), "{screen:?}");
        assert!(screen.contains("czerwony"), "{screen}");
    }

    #[test]
    fn an_approval_shows_the_choice_reason_variables_and_artifacts_not_raw_data() {
        let pending = approval(json!({
            "output_label": "approved",
            "reason": "Dokument jest kompletny.",
            "data": { "agent_session": "sess-1" },
            "variables": { "review_summary": "Wszystkie sekcje opisane." },
            "artifacts": { "review_doc": "docs/review.md" },
            "exit_code": null, "stdout": "", "stderr": ""
        }));
        let view: narsor_protocol::api::PendingHumanInputView =
            serde_json::from_value(pending.clone()).unwrap();
        let panel = narsor::tui::input_form::InputPanel::from_definition(
            &narsor_protocol::panel::define(&view, &|_| None),
            &|_| None,
        );
        let context: Vec<&str> = panel
            .context()
            .iter()
            .map(|line| line.text.as_str())
            .collect();
        assert_eq!(
            context,
            [
                "Zatwierdź przegląd dokumentu",
                "agent's choice: approved",
                "Dokument przeszedł przegląd.",
                "reason: Dokument jest kompletny.",
                "review_summary: Wszystkie sekcje opisane.",
                "review_doc: docs/review.md",
            ]
        );

        // The panel scrolls its context; the head of it is on screen.
        let mut app = opened(with_pending(running(), pending));
        let screen = draw_app(&mut app, 120, 40, false);
        assert!(screen.contains("agent's choice: approved"), "{screen}");
        assert!(!screen.contains("agent_session"), "no raw data:\n{screen}");
    }

    #[test]
    fn an_approval_without_a_reason_says_so() {
        let mut app = opened(with_pending(
            running(),
            approval(json!({
                "output_label": "approved",
                "variables": {},
                "exit_code": null, "stdout": "", "stderr": ""
            })),
        ));
        let screen = draw_app(&mut app, 120, 40, false);
        assert!(screen.contains("reason: no reason given"), "{screen}");
    }

    #[test]
    fn the_agent_reply_composer_sits_below_the_action_list_as_a_separate_field() {
        let mut app = opened(with_pending(running(), problem()));
        let screen = draw_app(&mut app, 120, 40, false);
        assert!(screen.contains("implemented"), "{screen}");
        assert!(screen.contains("Message to the agent"), "{screen}");
        assert!(!screen.contains("Write to the agent"), "{screen}");
        let action_row = screen
            .lines()
            .position(|line| line.contains("implemented"))
            .unwrap();
        let composer_row = screen
            .lines()
            .position(|line| line.contains("Message to the agent"))
            .unwrap();
        assert!(composer_row > action_row, "{screen}");
    }

    #[test]
    fn a_left_composer_folds_without_a_cursor_and_comes_back_with_its_draft() {
        let mut app = opened(with_pending(running(), problem()));
        press(&mut app, KeyCode::Down);
        type_text(&mut app, "szkic");
        let focused = draw_buffer(&mut app, 120, 40, false);
        assert!(!cursor_cells(&focused).is_empty());

        press(&mut app, KeyCode::Tab);
        let folded = draw_buffer(&mut app, 120, 40, false);
        assert!(cursor_cells(&folded).is_empty());
        assert!(screen(&folded).contains("[TAB] answer"));

        press(&mut app, KeyCode::Tab);
        let back = draw_buffer(&mut app, 120, 40, false);
        assert!(screen(&back).contains("szkic"));
    }

    #[test]
    fn a_three_row_composer_scrolls_its_cursor_back_to_the_first_line() {
        let mut app = opened(with_pending(running(), problem()));
        press(&mut app, KeyCode::Down);
        for (index, line) in ["line1", "line2", "line3", "line4"].into_iter().enumerate() {
            if index > 0 {
                app.on_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL));
            }
            type_text(&mut app, line);
        }
        for _ in 0..3 {
            press(&mut app, KeyCode::Up);
        }
        type_text(&mut app, "X");

        let screen = draw_app(&mut app, 120, 40, false);
        assert!(
            screen.contains("line1X"),
            "the cursor's row stays in view:\n{screen}"
        );
        assert!(
            screen.contains("line2"),
            "the next composer row stays visible:\n{screen}"
        );
        assert!(
            !screen.contains("line4"),
            "the cursor row controls scrolling:\n{screen}"
        );
    }

    #[test]
    fn a_short_panel_keeps_an_action_row_when_the_composer_is_present() {
        let mut app = opened(with_pending(running(), problem()));
        let screen = draw_app(&mut app, 60, 20, false);
        assert!(
            screen.contains("implemented"),
            "the action remains visible:\n{screen}"
        );
    }

    /// R12: with the keys on the actions the bracket is in the focus role;
    /// in the fields of the panel it is grey.
    #[test]
    fn the_bracket_on_the_actions_follows_the_focus_of_the_panel() {
        let mut app = opened(with_pending(running(), gate()));
        let buffer = draw_buffer(&mut app, 120, 40, false);
        assert_action_number(&buffer, "approved", 1);
        assert_not_bracketed(&buffer, "2   revise");

        // Leaving folds the panel: no bracket is left in the focus colour.
        press(&mut app, KeyCode::Tab);
        let buffer = draw_buffer(&mut app, 120, 40, false);
        assert!(!screen(&buffer).contains("approved"), "{}", screen(&buffer));
    }

    /// R12: a panel that appears while the keys are in the tab's content has
    /// a grey bracket.
    #[test]
    fn with_the_keys_in_the_tab_the_bracket_on_the_actions_is_grey() {
        let mut app = opened(running());
        assert!(!app.panel_focused());
        app.load(listing(
            vec![titled(with_pending(running(), gate()), "NAR-12")],
            "d",
        ));
        let buffer = draw_buffer(&mut app, 120, 40, false);
        assert!(!app.panel_focused(), "{}", screen(&buffer));
        assert_action_number(&buffer, "approved", 1);
    }

    /// Without colour the selected number stays visible and risk markers lead
    /// the description.
    #[test]
    fn without_colour_the_bracket_is_bold_and_keeps_the_markers() {
        let mut app = opened(with_pending(running(), gate()));
        let buffer = draw_buffer(&mut app, 120, 40, true);
        assert_action_number(&buffer, "approved", 1);

        let mut app = opened(with_pending(running(), problem()));
        let buffer = draw_buffer(&mut app, 120, 40, false);
        assert_action_number(&buffer, "implemented", 1);
        assert!(screen(&buffer).contains("! Problem"));
    }

    /// AE7, R17: six actions in a panel that fits five scroll inside the
    /// list; the question and the comment field stay where they were.
    #[test]
    fn ae7_the_actions_scroll_inside_the_panel_and_the_rest_stays() {
        let mut app = opened(with_pending(running(), six_actions()));
        press(&mut app, KeyCode::Char('1'));
        let before = draw_buffer(&mut app, 120, 24, false);
        let question = row_of(&before, "Czy zakres zmian");
        let field = row_of(&before, "comment (required)");
        let shown = (1..=6)
            .filter(|index| screen(&before).contains(&format!("out{index}")))
            .count();
        assert!(
            shown >= 4,
            "the action list remains visible:\n{}",
            screen(&before)
        );

        for _ in 0..5 {
            press(&mut app, KeyCode::Down);
        }
        let after = draw_buffer(&mut app, 120, 24, false);
        assert_action_number(&after, "out6", 6);
        assert_eq!(row_of(&after, "Czy zakres zmian"), question);
        assert_eq!(row_of(&after, "comment (required)"), field);
    }

    /// At 60×20 the action bracket moves with `j`.
    #[test]
    fn at_the_smallest_terminal_one_action_shows_and_j_scrolls() {
        let mut app = opened(with_pending(running(), gate()));
        let buffer = draw_buffer(&mut app, 60, 20, false);
        assert_action_number(&buffer, "approved", 1);
        assert!(screen(&buffer).contains("comment"), "{}", screen(&buffer));

        press(&mut app, KeyCode::Down);
        let buffer = draw_buffer(&mut app, 60, 20, false);
        assert_action_number(&buffer, "revise", 2);
    }

    /// R17: a refresh that builds the actions again keeps the highlighted
    /// one and where the list was scrolled.
    #[test]
    fn a_refresh_keeps_the_highlighted_action_and_the_scroll() {
        let mut app = opened(with_pending(running(), six_actions()));
        press(&mut app, KeyCode::Char('6'));
        draw_buffer(&mut app, 120, 24, false);
        press(&mut app, KeyCode::Up);
        let before = draw_buffer(&mut app, 120, 24, false);
        assert!(screen(&before).contains("6   out6"), "{}", screen(&before));

        app.on_detail_read(
            "a",
            1,
            DetailRead::Timeline(Ok(timeline(
                "a",
                vec![position(
                    "plan",
                    narsor_engine::engine::PositionStatus::Succeeded,
                )],
                None,
            ))),
        );
        let after = draw_buffer(&mut app, 120, 24, false);
        assert_eq!(screen(&before), screen(&after));
        assert_action_number(&after, "out5", 5);
    }

    #[test]
    fn narrow_the_description_goes_under_the_actions() {
        let mut app = opened(with_pending(running(), gate()));
        press(&mut app, KeyCode::Down);
        let screen = draw_app(&mut app, 64, 40, false);
        let rows: Vec<&str> = screen.lines().collect();
        let last_action = rows
            .iter()
            .position(|row| row.contains("reject"))
            .expect("the list");
        let description = rows
            .iter()
            .position(|row| row.contains("Description"))
            .expect("the description");
        assert!(description > last_action, "{screen}");
        assert!(screen.contains("↩ returns to the agent: plan"), "{screen}");
    }

    #[test]
    fn without_colour_the_markers_survive() {
        let mut app = opened(with_pending(running(), gate()));
        press(&mut app, KeyCode::Down);
        let question = draw_app(&mut app, 120, 40, true);
        assert!(
            question.contains('?') && question.contains('↩'),
            "{question}"
        );

        let mut app = opened(with_pending(running(), problem()));
        let problem = draw_app(&mut app, 120, 40, true);
        for marker in ["! Problem", "◆", "◆ conductor: Testy przechodzą."] {
            assert!(
                problem.contains(marker),
                "{marker:?} is missing:\n{problem}"
            );
        }
        assert!(
            problem.contains("variables.summary ◆"),
            "the proposed value is marked:\n{problem}"
        );
    }

    #[test]
    fn a_failed_provisioning_and_a_hostile_diagnosis_are_drawn_safely() {
        let failed = waiting_on(
            task("a", "interrupted", 1),
            AttentionKind::ProvisioningFailed,
            "provisioning-1",
            None,
        );
        let mut app = opened(failed);
        let screen = draw_app(&mut app, 120, 40, false);
        assert!(screen.contains("! Failed provisioning"), "{screen}");
        assert!(
            screen.contains("Start again") && screen.contains("Archive"),
            "{screen}"
        );
        assert!(screen.contains('!'), "the irreversible action is marked");

        // #308: the cause says what it means and what to do next; the
        // backend's own message stays below as the detail.
        let mut app = opened(crate::task_app_support::quota_refused("a"));
        let screen = draw_app(&mut app, 160, 50, false);
        assert!(
            screen.contains("The cluster quota has no room for the workload of this task."),
            "{screen}"
        );
        assert!(screen.contains("Next step: Free resources"), "{screen}");
        assert!(screen.contains("Detail: pods"), "{screen}");

        let mut hostile = gate();
        hostile["instruction"] = json!("pytanie\u{1b}[31m\u{202e}ewil\u{7}");
        let mut app = opened(with_pending(running(), hostile));
        let screen = draw_app(&mut app, 120, 40, false);
        assert!(
            !screen.contains('\u{1b}') && !screen.contains('\u{202e}') && !screen.contains('\u{7}'),
            "{screen}"
        );
    }
}

/// U11: the action menu, the lists of exits and links and the confirmation
/// window, drawn.
mod task_app_actions_render {
    use super::*;

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use narsor::api::ApiClient;
    use narsor::tui::task_app::{layout, TaskApp};
    use narsor_engine::controller_protocol::TaskSummary;
    use narsor_engine::domain::ExecutionStatus;

    use crate::task_app_support::{
        header_workspace, listing, task, titled, with_controller, with_header_workspaces, with_pr,
        with_runner,
    };

    fn press(app: &mut TaskApp, code: KeyCode) {
        app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
    }

    fn running() -> TaskSummary {
        with_runner(
            with_controller(task("a", "running", 1)),
            ExecutionStatus::Running,
            "review",
        )
    }

    fn opened(task: TaskSummary, keys: &str) -> TaskApp {
        let mut app = TaskApp::new(
            ApiClient::new("127.0.0.1:9".parse().unwrap(), "token"),
            "local",
            None,
        );
        app.load(listing(vec![titled(task, "NAR-12")], "c"));
        for key in keys.chars() {
            press(&mut app, KeyCode::Char(key));
        }
        app
    }

    fn draw_app(app: &mut TaskApp, width: u16, height: u16, no_color: bool) -> String {
        screen(&draw(width, height, |frame| {
            layout::render(frame, app, &Styles::new(no_color), Instant::now())
        }))
    }

    #[test]
    fn the_menu_shows_what_can_be_done_and_its_description() {
        let mut app = opened(running(), ".");
        let screen = draw_app(&mut app, 120, 40, false);
        for expected in [
            "Actions",
            "step 1 of 2",
            "Pause",
            "Stop",
            "Description",
            "finishes its step",
        ] {
            assert!(
                screen.contains(expected),
                "{expected:?} is missing:\n{screen}"
            );
        }
        // Only what can be done now: nothing greyed out with a reason. A
        // comment and a move are not entries of the panel; a run that has
        // not reached a terminal state is not archived (D80).
        for missing in [
            "Archive",
            "Release slot",
            "unavailable",
            "Write to the agent",
            "queue",
        ] {
            assert!(!screen.contains(missing), "{missing:?}:\n{screen}");
        }
    }

    #[test]
    fn the_menu_fits_a_narrow_terminal_with_the_description_under_it() {
        let mut app = opened(running(), ".");
        let screen = draw_app(&mut app, 64, 40, false);
        let rows: Vec<&str> = screen.lines().collect();
        let list = rows
            .iter()
            .position(|row| row.contains("Stop"))
            .expect("the list");
        let description = rows
            .iter()
            .position(|row| row.contains("Description"))
            .expect("the description");
        assert!(description > list, "{screen}");
    }

    /// R9, R12, R13: the panel has the keys, so its entry is marked in the
    /// focus role, and an entry keeps its own look.
    #[test]
    fn the_menu_marks_its_entry_in_focus_and_keeps_the_look_of_the_label() {
        let mut app = opened(running(), ".");
        let buffer = draw(120, 40, |frame| {
            layout::render(frame, &mut app, &Styles::new(false), Instant::now())
        });
        assert_action_number(&buffer, "Pause", 1);
        let y = row_of(&buffer, "| 1 | Pause");
        let x = column_in(&buffer, y, "Pause");
        assert_eq!(
            cell_at(&buffer, x, u16::try_from(y).unwrap()).1,
            Color::Reset
        );

        press(&mut app, KeyCode::Down);
        let buffer = draw(120, 40, |frame| {
            layout::render(frame, &mut app, &Styles::new(false), Instant::now())
        });
        assert_action_number(&buffer, "Stop", 2);
        assert!(!rows(&buffer)[row_of(&buffer, "Pause")].contains("| 1 |"));
    }

    #[test]
    fn the_bar_names_only_help_while_the_menu_is_open_and_is_empty_while_a_step_asks() {
        let mut app = opened(running(), ".");
        let menu = draw_app(&mut app, 120, 40, false);
        assert_eq!(menu.lines().last().unwrap().trim(), "? help", "{menu}");
        press(&mut app, KeyCode::Char('2'));
        press(&mut app, KeyCode::Enter);
        let asking = draw_app(&mut app, 120, 40, false);
        // The window shows its own keys; `?` is text there, so the bar is empty.
        assert!(
            asking.contains("Enter send") && asking.contains("Esc back"),
            "{asking}"
        );
        assert_eq!(asking.lines().last().unwrap().trim(), "", "{asking}");
    }

    /// KTD2, KTD9: the menu drops down right under the view name, the view
    /// stays drawn beside it, and the bar names only the menu's keys.
    #[test]
    fn the_view_menu_hangs_under_the_view_name_over_the_live_view() {
        let mut app = opened(running(), "q");
        let buffer = draw(100, 30, |frame| {
            layout::render(frame, &mut app, &Styles::new(false), Instant::now())
        });
        let name = column_in(&buffer, 0, "▾ Tasks");
        assert_eq!(cell_at(&buffer, name, 1).0, "╭", "{}", screen(&buffer));
        let lines = rows(&buffer);
        let order: Vec<usize> = [
            "Tasks ",
            "History",
            "Automations",
            "Repositories",
            "│ ───",
            "Harness",
            "Limit",
            "Help",
            "▸ Quit",
        ]
        .iter()
        .map(|item| {
            lines
                .iter()
                .skip(1)
                .position(|row| {
                    let right: String = row.chars().skip(usize::from(name)).collect();
                    right.contains(item)
                })
                .unwrap_or_else(|| panic!("{item:?} is missing:\n{}", screen(&buffer)))
        })
        .collect();
        assert!(order.windows(2).all(|pair| pair[0] < pair[1]), "{order:?}");
        assert!(
            lines.iter().any(|row| row.contains("NAR-12")),
            "the view stays"
        );
        assert_eq!(
            lines.last().unwrap().trim(),
            "Enter select  Esc close  q quit"
        );
        assert!(
            !screen(&buffer).contains("The unsent"),
            "no draft, no warning"
        );
    }

    /// R24: an unsent draft is named under Quit.
    #[test]
    fn the_view_menu_warns_under_wyjscie_while_a_draft_is_unsent() {
        let mut app = opened(running(), "");
        app.detail_mut().set_draft("a", "pół odpowiedzi");
        press(&mut app, KeyCode::Char('q'));
        let buffer = draw(100, 30, |frame| {
            layout::render(frame, &mut app, &Styles::new(false), Instant::now())
        });
        let warning = row_of(&buffer, "The unsent draft will be lost.");
        assert_eq!(warning, row_of(&buffer, "Quit") + 1, "{}", screen(&buffer));
    }

    /// The modal contract: the menu stays visible on the too-small screen.
    #[test]
    fn the_view_menu_stays_visible_in_a_too_small_terminal() {
        let mut app = opened(running(), "q");
        let screen = draw_app(&mut app, 30, 10, false);
        assert!(screen.contains("▸ Quit"), "{screen}");
        assert!(screen.contains("Menu"), "{screen}");
    }

    #[test]
    fn the_confirmation_step_says_what_will_happen_and_what_enter_and_esc_do() {
        let mut app = opened(running(), ".2");
        press(&mut app, KeyCode::Enter);
        let screen = draw_app(&mut app, 120, 40, false);
        for expected in [
            "Actions › Stop",
            "step 2 of 2",
            "Cuts the work in step \"review\" at once.",
            "safe point",
            "! irreversible",
            "Enter send",
            "Esc back",
        ] {
            assert!(
                screen.contains(expected),
                "{expected:?} is missing:\n{screen}"
            );
        }
        // The path and the step are in the frame title; the step content
        // starts on the first row inside the frame.
        let rows: Vec<&str> = screen.lines().collect();
        let frame_row = rows
            .iter()
            .position(|row| row.contains('╭') && row.contains("Actions"))
            .unwrap_or_else(|| panic!("no panel frame row:\n{screen}"));
        assert!(
            rows[frame_row].contains("Actions › Stop · step 2 of 2"),
            "{screen}"
        );
        assert!(rows[frame_row + 1].contains("Stop"), "{screen}");

        let finished = with_runner(
            with_controller(task("a", "running", 1)),
            ExecutionStatus::Completed,
            "done",
        );
        let mut app = opened(finished, ".2");
        press(&mut app, KeyCode::Enter);
        let screen = draw_app(&mut app, 100, 30, false);
        assert!(
            screen.contains("Actions › Archive")
                && screen.contains("Deletes the workload and the storage of the task.")
                && screen.contains("! irreversible"),
            "{screen}"
        );
    }

    #[test]
    fn the_confirmation_step_fits_a_small_terminal() {
        let mut app = opened(running(), ".2");
        press(&mut app, KeyCode::Enter);
        let screen = draw_app(&mut app, 80, 24, false);
        assert!(
            screen.contains("Cuts the work") && screen.contains("send"),
            "{screen}"
        );
    }

    #[test]
    fn without_colour_the_mark_of_risk_survives() {
        let mut app = opened(running(), ".2");
        let menu = draw_app(&mut app, 120, 40, true);
        assert!(menu.contains("! irreversible"), "{menu}");
        press(&mut app, KeyCode::Enter);
        let confirm = draw_app(&mut app, 120, 40, true);
        assert!(
            confirm.contains("! irreversible") && confirm.contains("Enter send"),
            "{confirm}"
        );
    }

    #[test]
    fn the_link_list_shows_the_addresses_it_would_open() {
        let task = with_header_workspaces(
            titled(running(), "NAR-12"),
            vec![
                with_pr(
                    header_workspace("code", "orders-api", "feat/x"),
                    "https://gitlab.example/g/api/-/merge_requests/42",
                ),
                header_workspace("docs", "orders-docs", "main"),
            ],
        );
        let mut app = opened(task, ".o");
        let screen = draw_app(&mut app, 120, 40, false);
        assert!(
            screen.contains("Actions › Open the link")
                && screen.contains("[code] PR #42")
                && screen.contains("https://gitlab.example/g/api/-/merge_requests/42"),
            "{screen}"
        );
        assert!(
            !screen.contains("[docs] PR"),
            "a workspace without a pull request is not in the list:\n{screen}"
        );
    }

    #[test]
    fn a_rule_sets_the_link_apart_from_the_server_actions() {
        let task = with_header_workspaces(
            titled(running(), "NAR-12"),
            vec![with_pr(
                header_workspace("code", "orders-api", "feat/x"),
                "https://gitlab.example/g/api/-/merge_requests/42",
            )],
        );
        let mut app = opened(task, ".");
        let screen = draw_app(&mut app, 120, 40, false);
        let rows: Vec<&str> = screen.lines().collect();
        let link = rows
            .iter()
            .position(|row| row.contains("Open the link"))
            .unwrap_or_else(|| panic!("no link entry:\n{screen}"));
        assert!(rows[link - 1].contains("────"), "{screen}");
        assert!(!rows[link - 2].contains("────"), "{screen}");
    }

    #[test]
    fn a_hostile_label_in_a_link_cannot_reach_the_terminal() {
        let task = with_header_workspaces(
            titled(running(), "NAR-12"),
            vec![with_pr(
                header_workspace("Ji\u{1b}[31mra\u{202e}", "orders-api", "main"),
                "https://jira.example/x",
            )],
        );
        let mut app = opened(task, ".o");
        let screen = draw_app(&mut app, 120, 40, false);
        assert!(
            !screen.contains('\u{1b}') && !screen.contains('\u{202e}'),
            "{screen}"
        );
    }

    /// The row and column of the panel's step line, with the panel open
    /// over the details on `tab`.
    fn panel_place_on(tab: narsor::tui::task_app::DetailTab) -> (usize, usize, String) {
        let mut app = opened(running(), "");
        press(&mut app, KeyCode::Enter);
        app.detail_mut().set_tab(tab);
        press(&mut app, KeyCode::Char('.'));
        let screen = draw_app(&mut app, 140, 40, false);
        let (row, column) = screen
            .lines()
            .enumerate()
            .find_map(|(row, line)| {
                line.find("step 1 of 2")
                    .map(|byte| (row, line[..byte].chars().count()))
            })
            .unwrap_or_else(|| panic!("no panel on {tab:?}:\n{screen}"));
        (row, column, screen)
    }

    #[test]
    fn the_panel_takes_the_same_place_on_every_tab_of_the_details() {
        // R13: where the conversation's form is, on every tab.
        use narsor::tui::task_app::DetailTab;
        let (row, column, conversation) = panel_place_on(DetailTab::Conversation);
        let tabs = conversation
            .lines()
            .position(|line| line.contains("Progress"))
            .expect("the tabs of the details");
        assert!(row > tabs, "under the tabs:\n{conversation}");
        for tab in DetailTab::ALL {
            let (other_row, other_column, screen) = panel_place_on(tab);
            assert_eq!(
                (other_row, other_column),
                (row, column),
                "{tab:?}:\n{screen}"
            );
            assert!(screen.contains("Pause"), "{tab:?}:\n{screen}");
        }
    }
}

mod task_app_conductor_render {
    use super::*;

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use narsor::api::ApiClient;
    use narsor::tui::task_app::detail::DetailRead;
    use narsor::tui::task_app::{layout, DetailTab, TaskApp};
    use narsor_engine::domain::ExecutionStatus;
    use narsor_protocol::controller::{ConductorReadResponse, ExecutionEventsSource};
    use serde_json::json;

    use crate::task_app_support::{
        chat_entry, conductor_view, listing, task, titled, with_conductor, with_controller,
        with_runner, without_conductor,
    };

    fn press(app: &mut TaskApp, code: KeyCode) {
        app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
    }

    fn running() -> narsor_engine::controller_protocol::TaskSummary {
        with_conductor(with_runner(
            with_controller(task("a", "running", 1)),
            ExecutionStatus::Running,
            "review",
        ))
    }

    /// The tab of task `a`, with a short conversation read.
    fn opened(task: narsor_engine::controller_protocol::TaskSummary, read: bool) -> TaskApp {
        let mut app = TaskApp::new(
            ApiClient::new("127.0.0.1:9".parse().unwrap(), "token"),
            "local",
            None,
        );
        app.load(listing(vec![titled(task, "NAR-12")], "c"));
        press(&mut app, KeyCode::Enter);
        app.detail_mut().set_tab(DetailTab::Conductor);
        if read {
            let view = conductor_view(
                vec![
                    chat_entry("m1", 1, "operator", "message", "Czy revise?", None),
                    chat_entry(
                        "m2",
                        2,
                        "conductor",
                        "message",
                        "Raczej revise — brak planu migracji.",
                        None,
                    ),
                    chat_entry(
                        "d1",
                        3,
                        "conductor",
                        "decision",
                        "Wybrano revise",
                        Some(
                            json!({ "kind": "choose_output", "decision_id": "d1", "confidence": "low", "rationale": "Brak planu." }),
                        ),
                    ),
                ],
                json!({
                    "chat_has_more": true,
                    "decisions": [{
                        "decision_id": "d1", "kind": "choose_output", "text": "Wybrano revise",
                        "at": "2026-10-09T12:00:00Z", "undone": false, "undoable": true
                    }]
                }),
            );
            app.on_detail_read(
                "a",
                1,
                DetailRead::Conductor(Ok(ConductorReadResponse::Available {
                    conductor: Box::new(view),
                    source: ExecutionEventsSource::Runner,
                })),
            );
        }
        app
    }

    fn draw_app(app: &mut TaskApp, width: u16, height: u16, no_color: bool) -> Buffer {
        draw(width, height, |frame| {
            layout::render(frame, app, &Styles::new(no_color), Instant::now())
        })
    }

    /// R2 through the app: the help of the details lists the keys of the
    /// shown tab and not those of another.
    #[test]
    fn the_help_lists_the_keys_of_the_shown_tab_only() {
        let mut app = opened(running(), false);
        app.on_key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE));
        assert!(app.is_help_open());
        let text = screen(&draw_app(&mut app, 120, 40, false));
        assert!(text.contains("Conductor — actions"), "{text}");
        assert!(text.contains("write to the conductor"), "{text}");
        assert!(!text.contains("read the state again"), "{text}");

        app.on_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
        app.detail_mut().set_tab(DetailTab::State);
        app.on_key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE));
        let text = screen(&draw_app(&mut app, 120, 40, false));
        assert!(text.contains("read the state again"), "{text}");
        assert!(!text.contains("write to the conductor"), "{text}");
    }

    #[test]
    fn wide_the_tab_has_the_conductor_the_roles_the_decision_and_the_keys() {
        let mut app = opened(running(), true);
        let text = screen(&draw_app(&mut app, 120, 30, false));
        for expected in [
            "Conductor",
            "◆ conductor · harness claude-code",
            "USER · Operator",
            "CONDUCTOR · Conductor",
            "Raczej revise — brak planu migracji.",
            "(decision; u — undo)",
            "confidence: low",
            "Tab write",
            "u undo decision",
            "m more entries",
        ] {
            assert!(text.contains(expected), "{expected:?} is missing:\n{text}");
        }
        assert!(!text.contains("h harness"), "no per-task choice:\n{text}");
    }

    #[test]
    fn narrow_the_tab_still_shows_the_conversation_and_the_keys() {
        let mut app = opened(running(), true);
        let text = screen(&draw_app(&mut app, 60, 20, false));
        assert!(text.contains("◆ conductor"), "{text}");
        // The header takes its rows first; the conversation follows its end,
        // so the latest entry — the conductor's decision — is the one in view.
        assert!(text.contains("CONDUCTOR · Conductor"), "{text}");
        assert!(text.contains("Wybrano revise"), "{text}");
        assert!(text.contains("Tab write"), "{text}");
    }

    #[test]
    fn the_conductors_entries_are_magenta_and_the_operators_cyan() {
        let mut app = opened(running(), true);
        let buffer = draw_app(&mut app, 120, 30, false);
        let width = usize::from(buffer.area.width);
        let fg_of = |needle: &str| {
            let row = row_of(&buffer, needle);
            let column = rows(&buffer)[row]
                .find(needle)
                .map(|byte| rows(&buffer)[row][..byte].chars().count())
                .unwrap();
            buffer.content()[row * width + column].fg
        };
        assert_eq!(
            fg_of("CONDUCTOR"),
            Color::Indexed(130),
            "the role colour of the conductor"
        );
        assert_eq!(fg_of("USER"), Color::Cyan);
        assert_eq!(fg_of("◆ conductor"), Color::Indexed(130));
    }

    #[test]
    fn without_colour_the_roles_are_told_apart_by_their_words() {
        let mut app = opened(running(), true);
        let buffer = draw_app(&mut app, 120, 30, true);
        let text = screen(&buffer);
        assert!(
            text.contains("USER") && text.contains("CONDUCTOR") && text.contains("◆ conductor"),
            "{text}"
        );
        assert!(
            buffer
                .content()
                .iter()
                .all(|cell| cell.fg == Color::Reset && cell.bg == Color::Reset),
            "NO_COLOR draws no colour at all"
        );
    }

    #[test]
    fn writing_shows_the_box_with_the_text_and_the_keys_of_the_box() {
        let mut app = opened(running(), true);
        press(&mut app, KeyCode::Tab);
        for character in "Dlaczego?".chars() {
            press(&mut app, KeyCode::Char(character));
        }
        let buffer = draw_app(&mut app, 120, 30, false);
        let text = screen(&buffer);
        assert!(text.contains("message (required)"), "{text}");
        assert!(cursor_follows(&buffer, "> Dlaczego?"), "{text}");
        assert!(
            text.contains("Enter send") && text.contains("Ctrl+J new line"),
            "{text}"
        );
        assert!(text.contains("Esc end typing"), "{text}");

        press(&mut app, KeyCode::Esc);
        let text = screen(&draw_app(&mut app, 120, 30, false));
        assert!(
            text.contains("✎ draft: Dlaczego?"),
            "the draft stays in view:\n{text}"
        );
    }

    #[test]
    fn a_task_without_a_conductor_shows_the_reason_and_not_the_box() {
        let mut app = opened(
            without_conductor(running(), "brak harnessu dyrygenta"),
            false,
        );
        let text = screen(&draw_app(&mut app, 120, 30, false));
        assert!(
            text.contains("◆ conductor unavailable: brak harnessu dyrygenta"),
            "{text}"
        );
        assert!(!text.contains("Tab write"), "{text}");
        let buffer = draw_app(&mut app, 100, 30, true);
        assert!(
            screen(&buffer).contains("conductor unavailable"),
            "no colour, still said in words"
        );
    }

    /// R16: the selected entry's bar is cyan while the keys are on the
    /// history, grey while the operator writes a message.
    #[test]
    fn the_bar_of_the_history_greys_while_the_operator_writes() {
        let mut app = opened(running(), true);
        let bar = |buffer: &Buffer| {
            let row = row_of(buffer, "Wybrano revise");
            let text = &rows(buffer)[row];
            let column = text[..text.find("Wybrano revise").unwrap()].chars().count();
            cell_at(buffer, u16::try_from(column).unwrap() - 4, row as u16)
        };
        let reading = draw_app(&mut app, 120, 30, false);
        assert_eq!(
            bar(&reading),
            ("│".to_string(), Color::Cyan),
            "{}",
            screen(&reading)
        );

        press(&mut app, KeyCode::Tab);
        let writing = draw_app(&mut app, 120, 30, false);
        assert_eq!(
            bar(&writing),
            ("│".to_string(), Color::DarkGray),
            "{}",
            screen(&writing)
        );
    }

    // The harness is no longer chosen per task on this tab; the list of
    // harnesses comes back as the global chooser, with its own
    // narrow-terminal test.

    #[test]
    fn the_row_under_the_chat_shows_while_the_conductor_works_and_is_gone_once_it_answered() {
        let mut app = opened(running(), false);
        let read = |app: &mut TaskApp, entries, extra| {
            app.on_detail_read(
                "a",
                1,
                DetailRead::Conductor(Ok(ConductorReadResponse::Available {
                    conductor: Box::new(conductor_view(entries, extra)),
                    source: ExecutionEventsSource::Runner,
                })),
            );
        };
        // The invocation is pending, not yet running: the conductor works.
        let pending = json!({
            "unanswered_chat": ["m1"],
            "working": [{ "purpose": "reply_to_chat", "trigger": "chat",
                          "since": "2026-10-09T11:59:00Z", "running": false }]
        });
        let question = chat_entry("m1", 1, "operator", "message", "Czy revise?", None);

        read(&mut app, vec![question], pending);
        let working = screen(&draw_app(&mut app, 120, 30, false));
        let answer = chat_entry("m2", 2, "conductor", "message", "Raczej revise.", None);
        read(&mut app, vec![answer], json!({}));
        let answered = screen(&draw_app(&mut app, 120, 30, false));

        let lines: Vec<&str> = working.lines().collect();
        let row = lines
            .iter()
            .position(|line| line.contains("⠋ the conductor works"));
        let chat = lines.iter().position(|line| line.contains("Czy revise?"));
        assert!(
            row.zip(chat).is_some_and(|(row, chat)| chat < row),
            "the row is under the chat:\n{working}"
        );
        assert!(answered.contains("Raczej revise."), "{answered}");
        assert!(!answered.contains("the conductor works"), "{answered}");
    }

    #[test]
    fn a_tiny_area_does_not_panic() {
        let mut app = opened(running(), true);
        for (width, height) in [(20, 6), (30, 8), (80, 5)] {
            draw_app(&mut app, width, height, false);
        }
        press(&mut app, KeyCode::Tab);
        draw_app(&mut app, 24, 7, false);
    }
}

/// U13: the new-task form, the unsent rows, the history and the repositories.
mod task_app_create_render {
    use super::*;

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use narsor::api::ApiClient;
    use narsor::tui::task_app::{layout, Request, TaskApp};
    use narsor_engine::domain::ParamType;

    use crate::task_app_support::{
        archived, archived_step, archived_timeline, capabilities, catalogue, catalogue_workflow,
        listing, queued, registry, repository, titled, with_workspaces, workflow_input, workspace,
    };

    fn press(app: &mut TaskApp, code: KeyCode) -> Request {
        app.on_key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn keys(app: &mut TaskApp, text: &str) {
        for character in text.chars() {
            press(app, KeyCode::Char(character));
        }
    }

    /// `Alt+digit`: the view at that place of the view menu.
    fn alt(app: &mut TaskApp, digit: char) -> Request {
        app.on_key(KeyEvent::new(KeyCode::Char(digit), KeyModifiers::ALT))
    }

    fn app() -> TaskApp {
        let mut app = TaskApp::new(
            ApiClient::new("127.0.0.1:9".parse().unwrap(), "token"),
            "local",
            None,
        );
        app.set_capabilities(capabilities(true));
        app.load(listing(
            vec![
                titled(queued("a", 1), "NAR-14"),
                titled(queued("b", 2), "NAR-12"),
            ],
            "c",
        ));
        app
    }

    fn open_form(app: &mut TaskApp) {
        keys(app, "n");
        app.open_new_task(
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
                                Some("how many times to retry"),
                            ),
                            workflow_input("dry_run", ParamType::Boolean, false, None),
                        ],
                    ),
                    vec![workspace("target_repo", None)],
                ),
                catalogue_workflow("fix-bug", "Poprawka błędu.", vec![]),
            ]),
            registry(vec![repository("narsor", "git@github.com:acme/narsor.git")]),
        );
    }

    /// The form opens on the ticket; the workflow's `ticket_id` is the fifth
    /// field, after the title, the repository and its branch.
    fn to_ticket_id(app: &mut TaskApp) {
        for _ in 0..4 {
            press(app, KeyCode::Down);
        }
    }

    fn draw_app(app: &mut TaskApp, width: u16, height: u16, no_color: bool) -> String {
        screen(&draw(width, height, |frame| {
            layout::render(frame, app, &Styles::new(no_color), Instant::now())
        }))
    }

    #[test]
    fn the_wide_form_folds_the_list_into_a_strip_and_keeps_the_untouched_task_list() {
        let mut app = app();
        open_form(&mut app);
        press(&mut app, KeyCode::Enter);
        to_ticket_id(&mut app);
        keys(&mut app, "NAR-18");
        let screen = draw_app(&mut app, 130, 34, false);
        for expected in [
            "New task",
            "→ goes to the end of the queue",
            "implement-feature",
            "Pełny cykl",
            "ticket_id (required) · numer zgłoszenia",
            "> NAR-18",
            "attempts",
            "dry_run",
            "> ‹ false ›",
            "target_repo",
            "> ‹ narsor ›",
            "no text field in this workflow",
            // The list of tasks is where it was.
            "Tasks",
            "NAR-14",
            "NAR-12",
        ] {
            assert!(screen.contains(expected), "{expected}:\n{screen}");
        }
    }

    #[test]
    fn the_narrow_form_takes_the_whole_screen_and_folds_the_list_into_a_strip() {
        let mut app = app();
        open_form(&mut app);
        press(&mut app, KeyCode::Enter);
        to_ticket_id(&mut app);
        keys(&mut app, "NAR-18");
        let screen = draw_app(&mut app, 72, 30, false);
        for expected in [
            "New task",
            "→ goes to the end of the queue",
            "implement-feature",
            "ticket_id",
            "> NAR-18",
        ] {
            assert!(screen.contains(expected), "{expected}:\n{screen}");
        }
        assert!(
            !screen.contains("╭ Tasks") && !screen.contains("╭▸ Tasks"),
            "the list gives way:\n{screen}"
        );
        for row in screen.lines() {
            assert!(row.chars().count() <= 72, "{row}");
        }
    }

    fn open_prompt_form(app: &mut TaskApp, texts: &[&str]) {
        keys(app, "n");
        let mut inputs = vec![
            workflow_input("ticket_id", ParamType::String, false, None),
            workflow_input("dry_run", ParamType::Boolean, false, None),
        ];
        for (position, name) in texts.iter().enumerate() {
            inputs.push(workflow_input(name, ParamType::Text, position == 0, None));
        }
        app.open_new_task(
            catalogue(vec![with_workspaces(
                catalogue_workflow("ship", "Wysyła zmianę.", inputs),
                vec![workspace("target_repo", None)],
            )]),
            registry(vec![repository("narsor", "git@github.com:acme/narsor.git")]),
        );
    }

    #[test]
    fn choosing_a_workflow_folds_the_list_and_gives_the_prompt_the_rest_of_the_screen() {
        for (width, height) in [(120, 30), (60, 20)] {
            let mut app = app();
            open_prompt_form(&mut app, &["prompt"]);
            let listed = draw_app(&mut app, width, height, false);
            assert!(listed.contains("Actions"), "{listed}");
            // On the list the fields give way: the description has the room.
            assert!(
                listed.contains("Description"),
                "{width}x{height}:\n{listed}"
            );
            assert!(
                !listed.contains("Ticket") && !listed.contains("Title"),
                "{width}x{height}:\n{listed}"
            );

            press(&mut app, KeyCode::Enter);
            // The focus starts on the first field; the prompt is the last,
            // after the form's own ticket and title fields and the branch.
            for _ in 0..6 {
                press(&mut app, KeyCode::Down);
            }
            keys(&mut app, "pierwsza");
            app.on_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL));
            keys(&mut app, "druga");
            let screen = draw_app(&mut app, width, height, false);
            for expected in [
                "ship",
                "Wysyła zmianę.",
                "prompt (required)",
                "> pierwsza",
                "  druga",
            ] {
                assert!(
                    screen.contains(expected),
                    "{width}x{height} {expected}:\n{screen}"
                );
            }
            assert!(
                !screen.contains("Actions") && !screen.contains("Description"),
                "{screen}"
            );
        }
    }

    /// The form over one workflow with a long description and a prompt, the
    /// keys on its first field.
    fn open_described_form(app: &mut TaskApp, description: &str) {
        keys(app, "n");
        app.open_new_task(
            catalogue(vec![catalogue_workflow(
                "ship",
                description,
                vec![
                    workflow_input("ticket_id", ParamType::String, false, None),
                    workflow_input("prompt", ParamType::Text, true, None),
                ],
            )]),
            registry(vec![repository("narsor", "git@github.com:acme/narsor.git")]),
        );
        press(app, KeyCode::Enter);
    }

    #[test]
    fn a_long_description_wraps_whole_inside_its_frame_at_any_width() {
        let description = "Pełny cykl wysyłki: plan, implementacja, przegląd, testy, \
                           wydanie i opis zmian w dzienniku, aż do zamknięcia zgłoszenia.";
        for width in [60u16, 64, 100, 130] {
            let mut app = app();
            open_described_form(&mut app, description);
            let screen = draw_app(&mut app, width, 34, false);
            // The text is cut at the frame, not at words, so compare the
            // frame's rows joined, without the spaces the cut may fall on.
            let lines: Vec<Vec<char>> = screen.lines().map(|row| row.chars().collect()).collect();
            let top = lines
                .iter()
                .position(|row| row.iter().collect::<String>().contains("╭ ship"))
                .expect("the strip");
            let left = lines[top].iter().position(|&c| c == '╭').unwrap();
            let left = lines[top]
                .iter()
                .enumerate()
                .skip(left)
                .find(|(i, _)| lines[top][*i..].iter().take(6).collect::<String>() == "╭ ship")
                .map(|(i, _)| i)
                .unwrap();
            let right = lines[top].iter().rposition(|&c| c == '╮').unwrap();
            let inside: String = lines[top + 1..]
                .iter()
                .take_while(|row| row.get(left) != Some(&'╰'))
                .map(|row| row[left + 1..right].iter().collect::<String>())
                .collect();
            let squashed = |text: &str| {
                text.chars()
                    .filter(|c| !c.is_whitespace())
                    .collect::<String>()
            };
            assert_eq!(
                squashed(&inside),
                squashed(description),
                "{width}:\n{screen}"
            );
            for row in screen.lines() {
                assert!(row.chars().count() <= usize::from(width), "{width}: {row}");
            }
        }
    }

    #[test]
    fn the_confirmation_window_is_drawn_even_in_a_terminal_too_small_for_the_form() {
        let mut app = app();
        open_described_form(&mut app, "Wysyła zmianę.");
        keys(&mut app, "NAR-1");
        for _ in 0..4 {
            app.on_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        }
        keys(&mut app, "tekst");
        app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.form_confirming());
        assert_eq!(app.key_context().base, Context::FormConfirm);
        for (width, height) in [(120, 34), (60, 20), (40, 10)] {
            let screen = draw_app(&mut app, width, height, false);
            assert!(
                screen.contains("Confirm the form?"),
                "{width}x{height}\n{screen}"
            );
        }
        // `?` is text in the form, so the bar offers nothing.
        let screen = draw_app(&mut app, 120, 34, false);
        let bar = screen.lines().last().unwrap();
        assert_eq!(bar.trim(), "", "{bar}");
        assert!(!bar.contains("quit"), "no global keys in the bar: {bar}");
        // `q` and `?` are not commands while the window is open, and not text.
        app.on_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE));
        app.on_key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE));
        assert!(app.form_confirming());
        assert!(!app.is_help_open());
        assert!(!app.should_quit());
        let screen = draw_app(&mut app, 120, 34, false);
        assert!(!screen.contains("Quit the TUI?"), "{screen}");
        // A paste does not reach the field behind it.
        app.on_paste("pasted");
        app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(!app.form_confirming());
        let screen = draw_app(&mut app, 120, 34, false);
        assert!(
            screen.contains("tekst") && !screen.contains("pasted"),
            "{screen}"
        );
    }

    #[test]
    fn the_field_in_edit_has_the_navy_fill_and_the_others_do_not() {
        let mut app = app();
        open_described_form(&mut app, "Wysyła zmianę.");
        let buffer = draw_buffer(&mut app, 120, 34, false);
        let fill = Styles::new(false).field_editing().bg;
        let filled: Vec<usize> = rows(&buffer)
            .iter()
            .enumerate()
            .filter(|(row, _)| {
                let width = usize::from(buffer.area.width);
                buffer.content()[row * width..(row + 1) * width]
                    .iter()
                    .any(|cell| Some(cell.bg) == fill)
            })
            .map(|(row, _)| row)
            .collect();
        assert!(!filled.is_empty(), "the field in edit is filled");
        // The bar shows the first field in edit; the prompt below is not.
        let prompt_row = row_of(&buffer, "prompt (required)");
        assert!(!filled.contains(&prompt_row), "{filled:?} vs {prompt_row}");
        // Without colour there is no fill at all.
        let plain = draw_buffer(&mut app, 120, 34, true);
        assert!(plain.content().iter().all(|cell| cell.bg == Color::Reset));
    }

    #[test]
    fn a_long_line_of_the_prompt_wraps_and_the_cursor_stays_in_view() {
        let mut app = app();
        open_prompt_form(&mut app, &["prompt"]);
        press(&mut app, KeyCode::Enter);
        for _ in 0..3 {
            press(&mut app, KeyCode::Down);
        }
        keys(&mut app, &"ab ".repeat(60));
        let screen = draw_app(&mut app, 60, 20, false);
        assert!(!screen.contains('▏'), "{screen}");
        assert!(
            screen.lines().all(|row| row.chars().count() <= 60),
            "{screen}"
        );
    }

    #[test]
    fn with_two_text_fields_the_focused_one_stretches_and_the_other_folds() {
        let mut app = app();
        open_prompt_form(&mut app, &["prompt", "notatki"]);
        press(&mut app, KeyCode::Enter);
        for line in ["1", "2", "3", "4", "5"] {
            keys(&mut app, line);
            app.on_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL));
        }
        press(&mut app, KeyCode::Enter);
        keys(&mut app, "notatki");
        let screen = draw_app(&mut app, 100, 30, false);
        assert!(
            screen.contains("notatki") && screen.contains("prompt (required)"),
            "{screen}"
        );
        assert!(
            !screen.contains("  4"),
            "a folded field shows three lines at most:\n{screen}"
        );
    }

    #[test]
    fn a_form_without_a_text_field_shows_the_bar_and_says_so() {
        let mut app = app();
        open_form(&mut app);
        press(&mut app, KeyCode::Enter);
        let screen = draw_app(&mut app, 100, 24, false);
        assert!(
            screen.contains("no text field in this workflow"),
            "{screen}"
        );
    }

    #[test]
    fn three_text_fields_leave_the_main_one_at_least_four_rows_at_60x30() {
        let mut app = app();
        open_prompt_form(&mut app, &["prompt", "notatki", "dodatki"]);
        press(&mut app, KeyCode::Enter);
        // The prompt is the main field, so it stands last: after the ticket,
        // the title, the repository and its branch, `ticket_id`, `dry_run` and
        // the two others. The arrow leaves a multi-line field only on the
        // second press.
        for _ in 0..10 {
            press(&mut app, KeyCode::Down);
        }
        for _ in 0..3 {
            keys(&mut app, "x");
            app.on_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL));
        }
        let screen = draw_app(&mut app, 60, 30, false);
        let rows: Vec<&str> = screen.lines().collect();
        let header = rows
            .iter()
            .position(|row| row.contains("prompt (required)"))
            .unwrap_or_else(|| panic!("{screen}"));
        let folded = rows.iter().position(|row| row.contains("notatki")).unwrap();
        assert!(folded < header, "{screen}");
        assert!(rows.len() > header + 4, "{screen}");
        for row in &rows[header + 1..header + 4] {
            assert!(row.contains('x'), "{screen}");
        }
    }

    #[test]
    fn the_form_reads_the_same_without_colour() {
        let mut app = app();
        open_form(&mut app);
        let coloured = draw_app(&mut app, 120, 30, false);
        let plain = draw_app(&mut app, 120, 30, true);
        assert_eq!(coloured, plain, "colour never carries information alone");
    }

    #[test]
    fn a_field_error_is_drawn_under_the_field() {
        let mut app = app();
        open_form(&mut app);
        press(&mut app, KeyCode::Enter);
        to_ticket_id(&mut app);
        keys(&mut app, "NAR-18");
        press(&mut app, KeyCode::Down);
        keys(&mut app, "1-2");
        for _ in 0..6 {
            let request = press(&mut app, KeyCode::Enter);
            if request != Request::None {
                assert!(matches!(request, Request::SendTask(_)));
                break;
            }
        }
        let screen = draw_app(&mut app, 130, 34, false);
        assert!(
            screen.contains("✗ Field 'attempts' needs an integer."),
            "{screen}"
        );
    }

    /// R12: the workflow list has a bracket in the focus role while the keys
    /// are on it;
    /// in the fields the list folds away and nothing breaks.
    #[test]
    fn tab_switches_to_the_task_list_and_enter_folds_the_workflow_list_into_fields() {
        let mut app = app();
        open_form(&mut app);
        let buffer = draw_buffer(&mut app, 130, 34, false);
        assert_bracketed(&buffer, "1 implement-feature", true, false);
        assert_not_bracketed(&buffer, "2 fix-bug");

        press(&mut app, KeyCode::Enter);
        let buffer = draw_buffer(&mut app, 130, 34, false);
        let folded = screen(&buffer);
        assert!(folded.contains("ticket_id"), "{folded}");
        assert!(!folded.contains("│ 1 implement-feature"), "{folded}");

        press(&mut app, KeyCode::Tab);
        let buffer = draw_buffer(&mut app, 130, 34, false);
        assert_frame(&buffer, 0, layout::LIST_WIDTH - 1, ROUNDED, Color::Cyan);
        assert!(screen(&buffer).contains("implement-feature"));
    }

    /// R12: the repositories have a bracket in the focus role on their list;
    /// with the keys in the fields of the form the bracket on its entry is
    /// grey.
    #[test]
    fn the_repositories_are_bracketed_by_the_focus_of_their_chooser() {
        let mut app = crate::task_app_support::with_owner_folder(app());
        alt(&mut app, '4');
        app.open_repositories(registry(vec![
            repository("docs", "git@github.com:acme/docs.git"),
            repository("narsor", "git@github.com:acme/narsor.git"),
        ]));
        let buffer = draw_buffer(&mut app, 130, 30, false);
        assert_bracketed(&buffer, "1 docs", true, false);
        assert_not_bracketed(&buffer, "2 narsor");

        keys(&mut app, "a");
        let buffer = draw_buffer(&mut app, 130, 30, false);
        assert_bracketed(&buffer, "1 add a repository", true, false);
        press(&mut app, KeyCode::Enter);
        let buffer = draw_buffer(&mut app, 130, 30, false);
        assert_bracketed(&buffer, "1 add a repository", false, false);
    }

    #[test]
    fn a_task_being_sent_and_one_not_sent_are_rows_with_their_own_details() {
        let mut app = app();
        open_form(&mut app);
        press(&mut app, KeyCode::Enter);
        to_ticket_id(&mut app);
        keys(&mut app, "NAR-18");
        let request = (0..7)
            .map(|_| press(&mut app, KeyCode::Enter))
            .find(|request| *request != Request::None)
            .unwrap_or(Request::None);
        let Request::SendTask(id) = request else {
            panic!("a send was expected");
        };
        let sending = draw_app(&mut app, 130, 30, false);
        assert_three_lines(&sending, "↻  id:task-", "   NAR-18", "   sending…");
        for expected in [
            "id:task-",
            "NAR-18",
            "sending…",
            "The server has not confirmed the task yet",
        ] {
            assert!(sending.contains(expected), "{expected}:\n{sending}");
        }
        assert!(
            sending.contains("NAR-14"),
            "the rows above stay:\n{sending}"
        );

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            app.perform(Request::SendTask(id.clone())).await;
            app.retry_outgoing_if_due(Instant::now() + std::time::Duration::from_secs(5))
                .await;
        });
        let unsent = draw_app(&mut app, 130, 30, false);
        assert_three_lines(&unsent, "!  id:task-", "   NAR-18", "   not sent");
        for expected in [
            "!  id:task-",
            "NAR-18",
            "not sent",
            "The data was kept",
            &id,
        ] {
            assert!(unsent.contains(expected), "{expected}:\n{unsent}");
        }
    }

    #[test]
    fn the_history_is_a_list_beside_read_only_details() {
        let mut app = app();
        alt(&mut app, '2');
        app.open_history(listing(
            vec![archived("old", "NAR-9", 5), archived("older", "NAR-8", 1)],
            "c",
        ));
        let screen = draw_app(&mut app, 130, 30, false);
        for expected in [
            "History",
            "NAR-9",
            "NAR-8",
            "Progress",
            "loading the progress",
        ] {
            assert!(screen.contains(expected), "{expected}:\n{screen}");
        }
        assert!(
            !screen.contains("NAR-14"),
            "the task list gives way:\n{screen}"
        );
        assert!(!screen.contains("archive "), "no status column:\n{screen}");

        // The bracket covers the line of the selected entry, and only of
        // it: cyan while the list has the focus, the rules across the whole
        // list from its first column.
        let buffer = draw_buffer(&mut app, 130, 30, false);
        let (selected, other) = history_rows(&buffer);
        let cell = |buffer: &Buffer, x: u16, y: usize| cell_at(buffer, x, y as u16);
        let bar = ("│".to_string(), Color::Cyan);
        assert_eq!(cell(&buffer, 1, selected), bar);
        for x in [1, 3] {
            assert_eq!(
                cell(&buffer, x, selected - 1),
                ("─".to_string(), Color::Cyan)
            );
            assert_eq!(
                cell(&buffer, x, selected + 1),
                ("─".to_string(), Color::Cyan)
            );
        }
        assert_eq!(cell(&buffer, 1, other).0, " ");
        assert!(none_reversed(buffer.content()));

        // With the focus in the details the same bracket is grey,
        // and no entry moves.
        press(&mut app, KeyCode::Enter);
        let details = draw_buffer(&mut app, 130, 30, false);
        assert_eq!(history_rows(&details), (selected, other));
        let grey = ("│".to_string(), Color::DarkGray);
        assert_eq!(cell(&details, 1, selected), grey);
        assert_eq!(
            cell(&details, 3, selected - 1),
            ("─".to_string(), Color::DarkGray)
        );
        assert_eq!(
            cell(&details, 3, selected + 1),
            ("─".to_string(), Color::DarkGray)
        );
    }

    /// An archived task with a ticket, a run that ended on 12 Nov and a cost.
    fn archived_with_run(
        id: &str,
        ticket: Option<&str>,
        cost: Option<f64>,
    ) -> narsor::controller_protocol::TaskSummary {
        use chrono::TimeZone;
        let mut task = archived(id, &format!("Raport {id}"), 24 * 40);
        task.ticket = ticket.map(str::to_string);
        task.workflow_id = "fix-bug".to_string();
        task.created_at = chrono::Utc.with_ymd_and_hms(2026, 11, 10, 9, 0, 0).unwrap();
        task.archived_run = Some(narsor_protocol::controller::ArchivedRunTotals {
            usage: cost.map(|cost| narsor_protocol::api::TaskUsage {
                cost_usd: Some(cost),
                total: Some(narsor_protocol::api::TokenCounts {
                    input: 304,
                    output: 72_000,
                    ..Default::default()
                }),
                conductor_cost_usd: Some(0.3),
                ..Default::default()
            }),
            ended_at: Some(
                chrono::Utc
                    .with_ymd_and_hms(2026, 11, 12, 12, 0, 0)
                    .unwrap(),
            ),
            outcome: None,
        });
        task
    }

    /// The line of the list that holds `needle`, from the list column only.
    fn list_line(screen: &str, needle: &str, width: u16) -> String {
        screen
            .lines()
            .map(|line| line.chars().take(usize::from(width)).collect::<String>())
            .find(|line| line.contains(needle))
            .unwrap_or_else(|| panic!("{needle:?} is not in the list:\n{screen}"))
    }

    /// Covers AE1: a row is one line with the ticket, the name, the workflow,
    /// the start, the end (the end of the last step, not the archive time) and
    /// the cost the header shows.
    #[test]
    fn ae1_a_history_row_is_one_line_with_dates_workflow_and_the_headers_cost() {
        use chrono::TimeZone;
        let stamp = narsor::tui::task_app::history_table::stamp;
        let mut app = app();
        alt(&mut app, '2');
        app.open_history(listing(
            vec![archived_with_run("old", Some("NAR-9"), Some(1.0))],
            "c",
        ));
        let screen = draw_app(&mut app, 250, 30, false);

        let row = list_line(&screen, "NAR-9", layout::list_width(250, true));

        let created = chrono::Utc.with_ymd_and_hms(2026, 11, 10, 9, 0, 0).unwrap();
        let ended = chrono::Utc
            .with_ymd_and_hms(2026, 11, 12, 12, 0, 0)
            .unwrap();
        for expected in [
            "Raport old",
            "fix-bug",
            stamp(created).as_str(),
            stamp(ended).as_str(),
            "total $1.30 · ✨ $1.00 ↑304 ↓72k · ⚡ $0.30",
        ] {
            assert!(row.contains(expected), "{expected}:\n{screen}");
        }
        assert!(!row.contains("archive "), "{row}");
        let order: Vec<usize> = ["NAR-9", "Raport old", "fix-bug", "total"]
            .iter()
            .map(|cell| row.find(cell).unwrap())
            .collect();
        assert!(order.windows(2).all(|pair| pair[0] < pair[1]), "{row}");
    }

    /// Covers AE2: a task with no cost shows a dash, and a task without a
    /// ticket an empty ticket cell; so does a summary of an older server.
    #[test]
    fn ae2_a_task_without_cost_or_ticket_has_a_dash_and_an_empty_cell() {
        let mut older = archived_with_run("older", Some("NAR-1"), None);
        older.archived_run = None;
        let mut app = app();
        alt(&mut app, '2');
        app.open_history(listing(
            vec![
                archived_with_run("first", Some("NAR-9"), Some(1.0)),
                archived_with_run("none", None, None),
                older,
            ],
            "c",
        ));
        let screen = draw_app(&mut app, 230, 30, false);
        let list = layout::list_width(230, true);

        for id in ["none", "older"] {
            let row = list_line(&screen, &format!("Raport {id}"), list);
            assert!(row.trim_end_matches('│').trim_end().ends_with('—'), "{row}");
        }
        // The name column stays aligned with the row that has a ticket.
        let column = |id: &str| {
            list_line(&screen, &format!("Raport {id}"), list)
                .find("Raport")
                .unwrap()
        };
        assert_eq!(column("older"), column("none"));
    }

    /// Covers AE2 of the outcome: each row says how its task ended, and a
    /// task whose server recorded no outcome (or an older server) says
    /// "unknown".
    #[test]
    fn a_history_row_shows_how_its_task_ended() {
        use narsor_protocol::controller::{TaskOutcomeKind, TaskOutcomeView, TerminalStatusView};
        let ended = |id: &str, kind, state: Option<&str>, status| {
            let mut task = archived_with_run(id, None, Some(1.0));
            task.archived_run.as_mut().unwrap().outcome = Some(TaskOutcomeView {
                kind,
                state: state.map(str::to_string),
                status,
                forced: false,
            });
            task
        };
        let mut app = app();
        alt(&mut app, '2');
        app.open_history(listing(
            vec![
                ended(
                    "one",
                    TaskOutcomeKind::Terminal,
                    Some("rejected"),
                    Some(TerminalStatusView::Failed),
                ),
                ended("two", TaskOutcomeKind::Stopped, Some("review"), None),
                ended(
                    "three",
                    TaskOutcomeKind::Unfinished,
                    Some("implement"),
                    None,
                ),
                archived_with_run("four", None, Some(1.0)),
                {
                    // Archived by force (`narsor-cli task archive --force`).
                    let mut task = ended("five", TaskOutcomeKind::Stopped, None, None);
                    task.archived_run
                        .as_mut()
                        .unwrap()
                        .outcome
                        .as_mut()
                        .unwrap()
                        .forced = true;
                    task
                },
            ],
            "c",
        ));
        let screen = draw_app(&mut app, 230, 30, false);
        let list = layout::list_width(230, true);

        for (id, expected) in [
            ("one", "failed"),
            ("two", "stopped"),
            ("three", "in implement"),
            ("four", "unknown"),
            ("five", "stopped (forced)"),
        ] {
            let row = list_line(&screen, &format!("Raport {id}"), list);
            assert!(row.contains(expected), "{id}: {row}");
        }
    }

    /// Covers AE3: the columns drop in the order of the origin as the list
    /// narrows, and ticket, name and end stay.
    #[test]
    fn ae3_the_history_columns_drop_by_priority_as_the_terminal_narrows() {
        let mut app = app();
        alt(&mut app, '2');
        app.open_history(listing(
            vec![archived_with_run("old", Some("NAR-9"), Some(1.0))],
            "c",
        ));
        // Dropped first to last: the cost split, the tokens, the start, the
        // workflow.
        let probes = ["⚡ $0.30", "↑304 ↓72k", "2026-11-10", "fix-bug"];
        let mut dropped = 0;
        for width in (100..=260).rev() {
            let screen = draw_app(&mut app, width, 30, false);
            let row = list_line(&screen, "NAR-9", layout::list_width(width, true));
            assert!(
                row.contains("Raport old") && row.contains("2026-11-12"),
                "{width}: {row}"
            );
            let now = probes.iter().filter(|probe| !row.contains(**probe)).count();
            assert!(now >= dropped, "{width}: a column came back:\n{row}");
            assert!(
                probes[..now].iter().all(|probe| !row.contains(*probe)),
                "{width}: a later column dropped before an earlier one:\n{row}"
            );
            dropped = now;
        }
        assert_eq!(dropped, probes.len());
    }

    /// Covers AE3 and R12: the header of the details keeps the whole cost
    /// split at the narrowest split layout, where its line does not fit on one
    /// row, while the list row has dropped it.
    /// The History list takes more of a wide terminal than the Tasks list
    /// does, and leaves its details their least width at the narrowest split.
    #[test]
    fn the_history_list_is_wider_than_the_tasks_list_and_the_details_keep_their_least() {
        use narsor::tui::task_app::Focus;
        for width in [layout::SPLIT_MIN_WIDTH, 140, 200] {
            let area = Rect::new(0, 0, width, 30);
            let tasks = layout::areas_of(area, Focus::List, false, false);
            let history = layout::areas_of(area, Focus::List, false, true);

            assert_eq!(tasks.list.unwrap().width, layout::LIST_WIDTH, "{width}");
            assert!(history.list.unwrap().width > layout::LIST_WIDTH, "{width}");
            assert!(
                history.detail.unwrap().width >= layout::HISTORY_DETAILS_MIN_WIDTH,
                "{width}"
            );
            assert_eq!(
                history.list.unwrap().width + history.detail.unwrap().width,
                width
            );
        }
    }

    #[test]
    fn ae3_the_details_header_keeps_the_full_cost_split_where_the_row_dropped_it() {
        let mut step = archived_step("plan", "claude", "opus", 1.0);
        step.usage = Some(narsor_protocol::api::PositionUsage {
            cost_usd: Some(1.0),
            total: Some(narsor_protocol::api::TokenCounts {
                input: 80_000,
                output: 5_000,
                ..Default::default()
            }),
            conductor_cost_usd: Some(0.1),
            conductor_total: Some(narsor_protocol::api::TokenCounts {
                input: 1_000,
                output: 100,
                ..Default::default()
            }),
            ..Default::default()
        });
        let mut app = app();
        alt(&mut app, '2');
        app.open_history(listing(
            vec![archived_with_run("old", Some("NAR-9"), Some(1.1))],
            "c",
        ));
        app.on_history_timeline("old", Ok(archived_timeline("old", vec![step])));

        let screen = draw_app(&mut app, layout::SPLIT_MIN_WIDTH, 30, false);

        for expected in ["total $1.10", "✨ $1.00 ↑80k ↓5k", "⚡ $0.10 ↑1k ↓100"] {
            assert!(screen.contains(expected), "{expected}:\n{screen}");
        }
        let list = layout::list_width(layout::SPLIT_MIN_WIDTH, true);
        let row = list_line(&screen, "NAR-9", list);
        assert!(!row.contains('⚡') && !row.contains("↑80k"), "{row}");
    }

    #[test]
    fn ae3_the_history_shows_the_archived_runs_total_cost_and_every_step() {
        let mut app = app();
        alt(&mut app, '2');
        app.open_history(listing(vec![archived("old", "NAR-9", 5)], "c"));
        app.on_history_timeline(
            "old",
            Ok(archived_timeline(
                "old",
                vec![
                    archived_step("plan", "claude", "opus", 0.4),
                    archived_step("implement", "codex", "gpt-5", 0.6),
                    archived_step("review", "claude", "sonnet", 0.2),
                ],
            )),
        );
        press(&mut app, KeyCode::Enter);
        keys(&mut app, "v");
        let screen = draw_app(&mut app, 180, 30, false);
        for expected in [
            "total $1.20",
            "plan #1",
            "implement #1",
            "review #1",
            "$0.40",
            "$0.60",
            "$0.20",
            "opus",
            "gpt-5",
            "sonnet",
            "codex",
        ] {
            assert!(screen.contains(expected), "{expected}:\n{screen}");
        }
        for absent in [
            "storage deleted",
            "following",
            "step conversation",
            "no conversation",
        ] {
            assert!(!screen.contains(absent), "{absent}:\n{screen}");
        }
    }

    fn many_steps(count: usize) -> Vec<narsor_protocol::api::Position> {
        (1..=count)
            .map(|n| archived_step(&format!("step{n:02}"), "claude", "opus", 0.1))
            .collect()
    }

    /// The history with `steps` of an archived run, the keys on its axis.
    fn history_axis(steps: Vec<narsor_protocol::api::Position>) -> TaskApp {
        let mut app = app();
        alt(&mut app, '2');
        app.open_history(listing(vec![archived("old", "NAR-9", 5)], "c"));
        app.on_history_timeline("old", Ok(archived_timeline("old", steps)));
        press(&mut app, KeyCode::Enter);
        app
    }

    /// What the axis column of the details shows: its first columns.
    fn axis_column(app: &mut TaskApp, width: u16, height: u16) -> String {
        let buffer = draw_buffer(app, width, height, false);
        rows(&buffer)
            .iter()
            .map(|row| {
                row.chars()
                    .skip(usize::from(layout::list_width(width, true)))
                    .take(18)
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn the_history_axis_scrolls_to_the_selected_step_in_both_layouts() {
        let mut app = history_axis(many_steps(30));
        keys(&mut app, "v");
        assert!(axis_column(&mut app, 130, 20).contains("step01"));
        press(&mut app, KeyCode::End);
        let axis = axis_column(&mut app, 130, 20);
        assert!(axis.contains("step30"), "{axis}");
        assert!(!axis.contains("step01"), "{axis}");
        press(&mut app, KeyCode::Home);
        let axis = axis_column(&mut app, 130, 20);
        assert!(axis.contains("step01"), "{axis}");
        assert!(!axis.contains("step30"), "{axis}");
    }

    #[test]
    fn the_selected_history_step_stays_in_view_across_the_layout_and_the_size() {
        let mut app = history_axis(many_steps(30));
        for _ in 0..9 {
            press(&mut app, KeyCode::Down);
        }
        assert!(axis_column(&mut app, 130, 20).contains("step10"));
        keys(&mut app, "v");
        assert!(axis_column(&mut app, 130, 20).contains("step10"));
        press(&mut app, KeyCode::End);
        assert!(axis_column(&mut app, 130, 40).contains("step30"));
        assert!(axis_column(&mut app, 130, 20).contains("step30"));
    }

    #[test]
    fn a_selected_archived_step_draws_only_the_step_list_across_the_tab() {
        let width = 220;
        let details = usize::from(width - layout::list_width(width, true));
        let label = "s".repeat(details / 2);
        let mut failed = archived_step(&label, "claude", "opus", 0.4);
        failed.status = narsor_protocol::api::PositionStatus::Failed;
        failed.error = Some("brak miejsca na dysku".to_string());
        failed.retry_pending = true;
        let mut app = history_axis(vec![failed]);
        app.start_detail_reads();
        assert!(!app.has_running(), "no conversation read starts");
        let screen = draw_app(&mut app, width, 30, false);
        for absent in [
            "✗ brak miejsca na dysku",
            "retry pending",
            "loading the step conversation",
            "storage deleted at archive",
        ] {
            assert!(!screen.contains(absent), "{absent}:\n{screen}");
        }
        let row = screen
            .lines()
            .find(|line| line.contains(&label))
            .unwrap_or_else(|| panic!("the full label is drawn:\n{screen}"));
        assert_eq!(screen.matches(&label).count(), 1, "{screen}");
        assert!(!row.contains('…'), "{row}");
        // The usage column ends the row: it lies right of the old 75% limit.
        let cost = row
            .find("$0.40")
            .map(|at| row[..at].chars().count())
            .unwrap();
        let old_limit = usize::from(layout::list_width(width, true)) + details * 3 / 4;
        assert!(cost > old_limit, "{row}");
    }

    #[test]
    fn the_history_tab_strip_has_only_progress_and_info() {
        let mut app = history_axis(many_steps(2));
        let screen = draw_app(&mut app, 130, 30, false);
        assert!(screen.contains("Progress"), "{screen}");
        assert!(screen.contains("Info"), "{screen}");
        for removed in ["Conversation", "Events", "Conductor", "State"] {
            assert!(!screen.contains(removed), "{removed}:\n{screen}");
        }
    }

    #[test]
    fn an_archived_task_without_a_kept_run_says_its_storage_is_gone() {
        let mut app = app();
        alt(&mut app, '2');
        app.open_history(listing(vec![archived("old", "NAR-9", 5)], "c"));
        let mut nothing_kept = archived_timeline("old", Vec::new());
        nothing_kept.timeline = None;
        app.on_history_timeline("old", Ok(nothing_kept));
        let screen = draw_app(&mut app, 130, 30, false);
        assert!(screen.contains("storage deleted at archive"), "{screen}");
    }

    #[test]
    fn a_failed_read_of_the_archived_run_says_why_not_that_the_storage_is_gone() {
        let mut app = app();
        alt(&mut app, '2');
        app.open_history(listing(vec![archived("old", "NAR-9", 5)], "c"));
        app.on_history_timeline(
            "old",
            Err(narsor::api::ClientError::Degraded {
                code: "busy".to_string(),
                message: "serwer zajęty".to_string(),
                retry_after: None,
            }),
        );
        let screen = draw_app(&mut app, 160, 30, false);
        assert!(
            screen.contains("could not load the progress: serwer zajęty"),
            "{screen}"
        );
        assert!(!screen.contains("storage deleted"), "{screen}");
    }

    /// The first screen rows of the selected history entry and of the other
    /// one, told apart by the bar beside the selected one.
    fn history_rows(buffer: &Buffer) -> (usize, usize) {
        let all = rows(buffer);
        let at = |needle: &str| {
            all.iter()
                .position(|row| {
                    row.chars()
                        .take(usize::from(layout::list_width(130, true)))
                        .collect::<String>()
                        .contains(needle)
                })
                .unwrap()
        };
        let barred = |row: usize| buffer[(1, row as u16)].symbol() != " ";
        let (nine, fix) = (at("NAR-9"), at("NAR-8"));
        assert_ne!(barred(nine), barred(fix), "{}", screen(buffer));
        if barred(nine) {
            (nine, fix)
        } else {
            (fix, nine)
        }
    }

    /// R6: the views of `n`, `H` and `R` have the same frames and the same
    /// rule of the focus as the tasks.
    #[test]
    fn the_new_task_history_and_repositories_frames_follow_the_focus() {
        let fresh = app;
        let list_right = layout::LIST_WIDTH - 1;
        let detail_left = layout::LIST_WIDTH;

        let mut app = fresh();
        open_form(&mut app);
        let buffer = draw_buffer(&mut app, 130, 34, false);
        assert_frame(&buffer, 0, list_right, ROUNDED, Color::DarkGray);
        assert_frame(&buffer, detail_left, 129, ROUNDED, Color::Cyan);
        assert!(rows(&buffer)[1].contains("New task"));

        // The History list is the wider one.
        let history_left = layout::list_width(130, true);
        let history_right = history_left - 1;
        let mut app = fresh();
        alt(&mut app, '2');
        app.open_history(listing(vec![archived("old", "NAR-9", 5)], "c"));
        let buffer = draw_buffer(&mut app, 130, 30, false);
        assert!(rows(&buffer)[1].contains("History"));
        assert_frame(&buffer, 0, history_right, ROUNDED, Color::Cyan);
        assert_frame(&buffer, history_left, 129, ROUNDED, Color::DarkGray);
        press(&mut app, KeyCode::Enter);
        let buffer = draw_buffer(&mut app, 130, 30, false);
        assert_frame(&buffer, 0, history_right, ROUNDED, Color::DarkGray);
        assert_frame(&buffer, history_left, 129, ROUNDED, Color::Cyan);
        assert!(rows(&buffer)[1].contains("NAR-9"));

        let mut app = fresh();
        alt(&mut app, '4');
        app.open_repositories(registry(vec![repository(
            "docs",
            "git@github.com:acme/docs.git",
        )]));
        let buffer = draw_buffer(&mut app, 130, 30, false);
        assert!(rows(&buffer)[1].contains("Repositories (1)"));
        assert_frame(&buffer, 0, 129, ROUNDED, Color::Cyan);
    }

    #[test]
    fn the_history_in_a_narrow_terminal_switches_between_the_list_and_the_details() {
        let mut app = app();
        alt(&mut app, '2');
        app.open_history(listing(vec![archived("old", "NAR-9", 5)], "c"));
        let list = draw_app(&mut app, 80, 24, false);
        assert!(list.contains("History") && list.contains("NAR-9"), "{list}");
        assert!(!list.contains("Progress"), "{list}");
        press(&mut app, KeyCode::Enter);
        let details = draw_app(&mut app, 80, 24, false);
        assert!(details.contains("Progress"), "{details}");
        assert_eq!(
            details.lines().last().unwrap().trim(),
            "? help",
            "{details}"
        );
    }

    /// R20: at the split width the repositories take the whole body, with
    /// no task list beside them.
    #[test]
    fn the_repositories_are_a_list_and_a_description_and_the_form_shows_its_refusal() {
        let mut app = crate::task_app_support::with_owner_folder(app());
        alt(&mut app, '4');
        app.open_repositories(registry(vec![
            repository("docs", "git@github.com:acme/docs.git"),
            repository("narsor", "git@github.com:acme/narsor.git"),
        ]));
        let list = draw_app(&mut app, 130, 30, false);
        for expected in [
            "Repositories (2)",
            "docs",
            "narsor",
            "git@github.com:acme/docs.git",
            "github",
            "branch main",
        ] {
            assert!(list.contains(expected), "{expected}:\n{list}");
        }
        assert!(
            !list.contains("╭ Tasks") && !list.contains("╭▸ Tasks"),
            "no task list beside:\n{list}"
        );

        keys(&mut app, "a");
        press(&mut app, KeyCode::Enter);
        keys(&mut app, "evil");
        let form = draw_app(&mut app, 130, 30, false);
        for expected in [
            "new repository",
            "add a repository",
            "id",
            "remote",
            "(required)",
        ] {
            assert!(form.contains(expected), "{expected}:\n{form}");
        }
    }

    #[test]
    fn removing_a_repository_asks_in_the_window_of_every_action_with_a_bang() {
        let mut app = crate::task_app_support::with_owner_folder(app());
        alt(&mut app, '4');
        app.open_repositories(registry(vec![repository(
            "docs",
            "git@github.com:acme/docs.git",
        )]));
        keys(&mut app, "d");
        let screen = draw_app(&mut app, 130, 30, false);
        for expected in [
            "Delete the repository !",
            "Deletes the repository docs",
            "confirm",
            "cancel",
        ] {
            assert!(screen.contains(expected), "{expected}:\n{screen}");
        }
    }
}

/// U5: the default harness in the header, shortened in its order, and the
/// list `h` opens.
mod task_app_harness_render {
    use super::*;

    use narsor::api::ApiClient;
    use narsor::tui::task_app::{layout, TaskApp};

    use crate::task_app_support::{
        harness_selection, listing, queued, titled, waiting_for_capacity, HARNESSES,
    };

    /// A live application whose queue reports 2 of 3 slots taken, and whose
    /// daemon runs on `claude-code` from the configuration, or on
    /// `override_harness`.
    fn app(override_harness: Option<&str>) -> TaskApp {
        let mut app = TaskApp::new(
            ApiClient::new("127.0.0.1:9".parse().unwrap(), "token"),
            "local",
            None,
        );
        app.load(listing(
            vec![titled(
                waiting_for_capacity(queued("a", 1), 1, 2, 3),
                "NAR-12",
            )],
            "c",
        ));
        app.set_harness_selection(harness_selection(
            "claude-code",
            override_harness,
            &HARNESSES,
        ));
        app
    }

    fn header(app: &mut TaskApp, width: u16) -> String {
        let buffer = draw(width, 24, |frame| {
            layout::render(frame, app, &Styles::new(true), Instant::now())
        });
        rows(&buffer).remove(0)
    }

    #[test]
    fn wide_the_header_has_everything() {
        let top = header(&mut app(None), 120);
        for expected in [
            "narsor · local ● live",
            "harness claude-code (config)",
            "slots 2/3",
            "? 0 · ! 0",
        ] {
            assert!(top.contains(expected), "{expected:?} is missing: {top:?}");
        }
    }

    #[test]
    fn at_80_columns_the_slots_go_first() {
        let top = header(&mut app(None), 80);
        assert!(!top.contains("slots"), "{top:?}");
        for expected in [
            "narsor · local",
            "harness claude-code (config)",
            "? 0 · ! 0",
        ] {
            assert!(top.contains(expected), "{expected:?} is missing: {top:?}");
        }
    }

    #[test]
    fn at_60_columns_the_view_name_stays_whole_and_the_harness_name_gives_way() {
        let top = header(&mut app(None), 60);
        assert!(!top.contains("slots"), "{top:?}");
        assert!(!top.contains("local"), "{top:?}");
        for expected in ["narsor", "▾ Tasks ", "harness claude-c… (cfg)", "? 0 · ! 0"] {
            assert!(top.contains(expected), "{expected:?} is missing: {top:?}");
        }
    }

    #[test]
    fn a_name_too_long_for_the_row_is_cut_and_the_counters_stay() {
        let long = "a-very-long-harness-name-from-a-plugin";
        let mut app = app(Some(long));
        let mut snapshot = app.harness_selection().unwrap().clone();
        snapshot.supported.push(long.to_string());
        app.set_harness_selection(snapshot);
        let top = header(&mut app, 60);
        assert_eq!(top.chars().count(), 60);
        assert!(top.contains("harness a-very-long"), "{top:?}");
        assert!(top.contains('…'), "{top:?}");
        assert!(top.contains("? 0 · ! 0"), "{top:?}");
        assert!(!top.contains(long), "{top:?}");
    }

    #[test]
    fn before_the_first_read_the_header_says_it_does_not_know() {
        let mut app = TaskApp::new(
            ApiClient::new("127.0.0.1:9".parse().unwrap(), "token"),
            "local",
            None,
        );
        app.load(listing(vec![], "c"));
        assert!(header(&mut app, 120).contains("harness ? "));
    }

    #[test]
    fn the_harness_list_fits_a_narrow_terminal() {
        let mut app = app(None);
        assert!(app.open_harness());
        let buffer = draw(64, 24, |frame| {
            layout::render(frame, &mut app, &Styles::new(false), Instant::now())
        });
        let text = screen(&buffer);
        for expected in [
            " Default harness ",
            "● default from the config (claude-code)",
            "claude-code",
            "codex",
            "opencode",
        ] {
            assert!(text.contains(expected), "{expected:?} is missing:\n{text}");
        }
        let y = u16::try_from(row_of(&buffer, " Default harness ")).unwrap();
        let x = column_of(&buffer, y, 0, "╭").expect("the list's frame");
        assert_eq!(cell_at(&buffer, x, y).1, Color::Cyan, "the focus frame");
        assert_bracketed(&buffer, "1 ● default from the config", true, false);
    }

    #[test]
    fn the_list_help_has_no_harness_key_and_the_bar_only_menu_and_help() {
        let mut app = app(None);
        let buffer = draw(160, 24, |frame| {
            layout::render(frame, &mut app, &Styles::new(true), Instant::now())
        });
        assert_eq!(rows(&buffer).last().unwrap().trim(), "Esc menu  ? help");
        app.on_key(crossterm::event::KeyEvent::from(
            crossterm::event::KeyCode::Char('?'),
        ));
        let buffer = draw(160, 50, |frame| {
            layout::render(frame, &mut app, &Styles::new(true), Instant::now())
        });
        let help = screen(&buffer);
        assert!(!help.contains("default agent harness"), "{help}");
        assert!(help.contains("F5"), "{help}");
    }
}

/// U4: the bracketed list, drawn on its own.
mod bracketed_list_render {
    use super::*;

    use narsor::tui::selection::{bar_prefix, render_bracketed_list, render_bracketed_list_plain};
    use narsor::tui::style::Role;
    use ratatui::text::{Line, Span};

    /// `count` items of two lines each: a red `!` and a name, then a detail.
    fn items(styles: &Styles, count: usize) -> Vec<Vec<Line<'static>>> {
        (0..count)
            .map(|index| {
                vec![
                    Line::from(vec![
                        Span::styled("!", styles.of(Role::Problem)),
                        Span::raw(format!(" item {index}")),
                    ]),
                    Line::raw(format!("detail {index}")),
                ]
            })
            .collect()
    }

    fn draw_list(
        width: u16,
        height: u16,
        styles: &Styles,
        items: &[Vec<Line<'static>>],
        selected: Option<usize>,
        focused: bool,
        top: &mut usize,
    ) -> Buffer {
        draw(width, height, |frame| {
            render_bracketed_list(
                frame,
                Rect::new(0, 0, width, height),
                styles,
                items,
                selected,
                focused,
                top,
            );
        })
    }

    /// Whether row `y` is a rule of `marks` across the whole width, from
    /// column 0 to the right edge.
    fn is_full_rule(buffer: &Buffer, y: u16, marks: SelectionMarks) -> bool {
        is_rule(buffer, y, 0..buffer.area.width, marks)
    }

    /// The rows of `buffer` that are rules.
    fn rule_rows(buffer: &Buffer) -> Vec<u16> {
        (0..buffer.area.height)
            .filter(|&y| buffer[(0, y)].symbol() == "─")
            .collect()
    }

    fn no_marks(buffer: &Buffer) -> bool {
        buffer
            .content()
            .iter()
            .all(|cell| !["━", "─", "┃", "│"].contains(&cell.symbol()))
    }

    #[test]
    fn a_focused_selection_is_a_thin_cyan_bracket_with_full_width_rules() {
        let styles = Styles::new(false);
        let mut top = 0;
        let buffer = draw_list(20, 10, &styles, &items(&styles, 3), Some(1), true, &mut top);
        let screen = screen(&buffer);
        assert_eq!(row_of(&buffer, "item 0"), 0, "{screen}");
        assert_eq!(row_of(&buffer, "item 1"), 3, "{screen}");
        assert_eq!(row_of(&buffer, "item 2"), 6, "{screen}");
        assert!(
            is_full_rule(&buffer, 2, styles.selection_marks(true)),
            "{screen}"
        );
        assert!(
            is_full_rule(&buffer, 5, styles.selection_marks(true)),
            "{screen}"
        );
        for y in [3, 4] {
            assert_eq!(cell_at(&buffer, 0, y), ("│".to_string(), Color::Cyan));
            assert_eq!(cell_at(&buffer, 1, y).0, " ");
        }
        assert_eq!(cell_at(&buffer, 0, 2), ("─".to_string(), Color::Cyan));
        for y in [8usize, 9] {
            assert!(rows(&buffer)[y].trim().is_empty(), "{screen}");
        }
        assert_eq!(cell_at(&buffer, 0, 0).0, " ", "an item outside the bracket");
        assert_eq!(cell_at(&buffer, 2, 0).0, "!", "content keeps its column");
        assert_eq!(cell_at(&buffer, 2, 3).0, "!", "content keeps its column");
    }

    #[test]
    fn without_focus_the_same_bracket_is_thin_and_grey() {
        let styles = Styles::new(false);
        let mut top = 0;
        let buffer = draw_list(
            20,
            10,
            &styles,
            &items(&styles, 3),
            Some(1),
            false,
            &mut top,
        );
        assert!(
            is_full_rule(&buffer, 2, styles.selection_marks(false)),
            "{}",
            screen(&buffer)
        );
        assert!(is_full_rule(&buffer, 5, styles.selection_marks(false)));
        assert_eq!(cell_at(&buffer, 0, 5), ("─".to_string(), Color::DarkGray));
        for y in [3, 4] {
            assert_eq!(cell_at(&buffer, 0, y), ("│".to_string(), Color::DarkGray));
        }
    }

    #[test]
    fn without_colour_the_bracket_speaks_through_bold_and_dim() {
        let styles = Styles::new(true);
        let list = items(&styles, 3);
        let mut top = 0;
        let focused = draw_list(20, 10, &styles, &list, Some(1), true, &mut top);
        assert!(
            is_full_rule(&focused, 2, styles.selection_marks(true))
                && is_full_rule(&focused, 5, styles.selection_marks(true))
        );
        assert_eq!(focused[(0, 3)].symbol(), "│");
        assert!(bold_at(&focused, 0, 3) && bold_at(&focused, 5, 2));
        let unfocused = draw_list(20, 10, &styles, &list, Some(1), false, &mut top);
        assert!(
            is_full_rule(&unfocused, 2, styles.selection_marks(false))
                && is_full_rule(&unfocused, 5, styles.selection_marks(false))
        );
        assert_eq!(unfocused[(0, 3)].symbol(), "│");
        for (x, y) in [(0, 3), (5, 2)] {
            assert!(unfocused[(x, y)].modifier.contains(Modifier::DIM));
            assert!(!bold_at(&unfocused, x, y));
        }
        for buffer in [&focused, &unfocused] {
            assert!(none_reversed(buffer.content()), "{}", screen(buffer));
            assert!(
                no_colour_but_the_selection_fill(buffer.content(), &styles),
                "{}",
                screen(buffer)
            );
        }
    }

    /// AE1: the plain variant brackets like the filled one and draws no fill.
    #[test]
    fn the_plain_bracket_has_the_bar_and_the_rules_and_no_fill() {
        for no_color in [false, true] {
            let styles = Styles::new(no_color);
            let fill = styles.selection_fill().bg;
            let list = items(&styles, 3);
            let (width, height) = (20, 10);
            let area = Rect::new(0, 0, width, height);
            for focused in [true, false] {
                let mut top = 0;
                let plain = draw(width, height, |frame| {
                    render_bracketed_list_plain(
                        frame,
                        area,
                        &styles,
                        &list,
                        Some(1),
                        focused,
                        &mut top,
                    );
                });
                let filled = draw_list(width, height, &styles, &list, Some(1), focused, &mut 0);
                let marks = styles.selection_marks(focused);
                assert!(is_full_rule(&plain, 2, marks) && is_full_rule(&plain, 5, marks));
                for y in [3, 4] {
                    assert!(is_mark(&plain[(0, y)], "│", marks), "{}", screen(&plain));
                }
                assert_eq!(rule_rows(&plain), rule_rows(&filled));
                assert!(
                    plain.content().iter().all(|cell| cell.bg == Color::Reset),
                    "{}",
                    screen(&plain)
                );
                assert!(
                    fill.is_none() || filled.content().iter().any(|cell| Some(cell.bg) == fill),
                    "the filled list still fills"
                );
                assert!(none_reversed(plain.content()));
            }
        }
    }

    #[test]
    fn an_area_lower_than_the_plain_bracket_keeps_the_bar_alone() {
        let styles = Styles::new(false);
        let list = items(&styles, 3);
        let mut top = 0;
        let buffer = draw(20, 2, |frame| {
            render_bracketed_list_plain(
                frame,
                Rect::new(0, 0, 20, 2),
                &styles,
                &list,
                Some(1),
                true,
                &mut top,
            );
        });
        assert!(rule_rows(&buffer).is_empty(), "{}", screen(&buffer));
        assert_eq!(buffer[(0, 0)].symbol(), "│");
        assert_eq!(buffer[(0, 1)].symbol(), "│");
    }

    #[test]
    fn the_selected_content_keeps_its_own_colours() {
        let styles = Styles::new(false);
        let mut top = 0;
        let buffer = draw_list(20, 10, &styles, &items(&styles, 3), Some(1), true, &mut top);
        assert_eq!(cell_at(&buffer, 2, 3), ("!".to_string(), Color::Red));
        assert_eq!(cell_at(&buffer, 4, 3), ("i".to_string(), Color::Reset));
        assert!(none_reversed(buffer.content()), "{}", screen(&buffer));
    }

    #[test]
    fn rules_are_only_around_the_selected_item_and_the_others_stack() {
        let styles = Styles::new(false);
        let list = items(&styles, 3);
        let mut top = 0;
        let first = draw_list(20, 10, &styles, &list, Some(0), true, &mut top);
        let screen = super::screen(&first);
        assert_eq!(rule_rows(&first), vec![0, 3], "{screen}");
        assert_eq!(row_of(&first, "item 0"), 1, "{screen}");
        assert_eq!(row_of(&first, "item 1"), 4, "{screen}");
        assert_eq!(row_of(&first, "item 2"), 6, "unselected items are adjacent");
        assert_eq!(row_of(&first, "detail 1"), 5);
    }

    #[test]
    fn moving_the_selection_moves_the_rules_and_shifts_the_neighbours() {
        let styles = Styles::new(false);
        let list = items(&styles, 3);
        let mut top = 0;
        let first = draw_list(20, 10, &styles, &list, Some(0), true, &mut top);
        let second = draw_list(20, 10, &styles, &list, Some(1), true, &mut top);
        assert_eq!(row_of(&first, "item 1"), 4);
        assert_eq!(row_of(&second, "item 1"), 3, "the rule moved above it");
        assert_eq!(row_of(&first, "item 0"), 1);
        assert_eq!(row_of(&second, "item 0"), 0, "no rule above it any more");
        assert_eq!(rule_rows(&second), vec![2, 5]);
        assert_eq!(row_of(&second, "item 2"), 6, "below both rules, as before");
    }

    #[test]
    fn the_first_item_has_its_rule_in_the_first_row() {
        let styles = Styles::new(false);
        let list = items(&styles, 3);
        let mut top = 0;
        let first = draw_list(20, 10, &styles, &list, Some(0), true, &mut top);
        assert!(
            is_full_rule(&first, 0, styles.selection_marks(true))
                && is_full_rule(&first, 3, styles.selection_marks(true))
        );
        let last = draw_list(20, 10, &styles, &list, Some(2), true, &mut top);
        assert!(
            is_full_rule(&last, 4, styles.selection_marks(true))
                && is_full_rule(&last, 7, styles.selection_marks(true)),
            "{}",
            screen(&last)
        );
        assert_eq!(top, 0, "everything fits, nothing scrolls");
    }

    #[test]
    fn a_long_list_scrolls_just_enough_for_the_selected_item_and_its_rules() {
        let styles = Styles::new(false);
        let list = items(&styles, 10);
        let mut top = 0;
        let buffer = draw_list(20, 10, &styles, &list, Some(9), true, &mut top);
        let screen = screen(&buffer);
        assert_eq!(top, 6, "{screen}");
        assert_eq!(row_of(&buffer, "item 6"), 0, "{screen}");
        assert_eq!(row_of(&buffer, "item 9"), 7, "{screen}");
        assert!(
            is_full_rule(&buffer, 6, styles.selection_marks(true))
                && is_full_rule(&buffer, 9, styles.selection_marks(true)),
            "{screen}"
        );

        for (selected, expected_row) in [(8, 5), (7, 3), (6, 1)] {
            let buffer = draw_list(20, 10, &styles, &list, Some(selected), true, &mut top);
            assert_eq!(top, 6, "the bracket still fits: the view stays");
            assert_eq!(row_of(&buffer, &format!("item {selected}")), expected_row);
        }
        let buffer = draw_list(20, 10, &styles, &list, Some(5), true, &mut top);
        assert_eq!(top, 5, "one item up, one step of the view");
        assert!(
            is_full_rule(&buffer, 0, styles.selection_marks(true))
                && is_full_rule(&buffer, 3, styles.selection_marks(true)),
            "{}",
            super::screen(&buffer)
        );
    }

    #[test]
    fn a_refresh_keeps_the_first_item_in_view() {
        let styles = Styles::new(false);
        let list = items(&styles, 10);
        let mut top = 3;
        let before = draw_list(20, 10, &styles, &list, Some(4), true, &mut top);
        assert_eq!(top, 3);
        let after = draw_list(
            20,
            10,
            &styles,
            &items(&styles, 10),
            Some(4),
            true,
            &mut top,
        );
        assert_eq!(top, 3, "a refresh does not move the view");
        assert_eq!(screen(&before), screen(&after));
        assert_eq!(row_of(&after, "item 3"), 0);
    }

    #[test]
    fn no_selection_and_no_items_draw_no_marks() {
        let styles = Styles::new(false);
        let mut top = 0;
        let unselected = draw_list(20, 10, &styles, &items(&styles, 3), None, true, &mut top);
        assert!(no_marks(&unselected), "{}", screen(&unselected));
        assert_eq!(row_of(&unselected, "item 0"), 0);
        assert_eq!(row_of(&unselected, "item 2"), 4, "items stack directly");
        let past_the_end = draw_list(20, 10, &styles, &items(&styles, 3), Some(5), true, &mut top);
        assert!(no_marks(&past_the_end));
        let empty = draw_list(20, 10, &styles, &[], Some(0), true, &mut top);
        assert!(screen(&empty).trim().is_empty());
        assert_eq!(top, 0);
    }

    #[test]
    fn an_area_lower_than_the_bracket_keeps_the_bar_alone() {
        let styles = Styles::new(false);
        let list = items(&styles, 3);
        let mut top = 0;
        let buffer = draw_list(20, 3, &styles, &list, Some(2), true, &mut top);
        let screen = screen(&buffer);
        assert_eq!(row_of(&buffer, "item 2"), 0, "{screen}");
        assert_eq!(cell_at(&buffer, 0, 0), ("│".to_string(), Color::Cyan));
        assert_eq!(cell_at(&buffer, 0, 1).0, "│");
        assert!(!screen.contains('─'), "{screen}");
        for (width, height) in [(1, 1), (2, 2), (0, 0), (3, 1)] {
            let mut top = 0;
            draw_list(width, height, &styles, &list, Some(1), true, &mut top);
        }
    }

    #[test]
    fn the_bar_prefix_follows_the_focus_rule() {
        let styles = Styles::new(false);
        let focused = bar_prefix(&styles, true, true);
        assert_eq!(focused.content, "│ ");
        assert_eq!(focused.style.fg, Some(Color::Cyan));
        let unfocused = bar_prefix(&styles, true, false);
        assert_eq!(unfocused.content, "│ ");
        assert_eq!(unfocused.style.fg, Some(Color::DarkGray));
        assert_eq!(bar_prefix(&styles, false, true).content, "  ");
    }
}

mod active_field_fill {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    const WIDTH: u16 = 40;

    fn key(chooser: &mut Chooser, code: KeyCode, modifiers: KeyModifiers) {
        chooser.on_key(KeyEvent::new(code, modifiers));
    }

    fn type_text(chooser: &mut Chooser, text: &str) {
        for character in text.chars() {
            key(chooser, KeyCode::Char(character), KeyModifiers::NONE);
        }
    }

    fn form(field: ChooserField) -> Chooser {
        let mut chooser = Chooser::new(vec![ChooserItem::new("go", "Start.").with_field(field)]);
        key(&mut chooser, KeyCode::Tab, KeyModifiers::NONE);
        chooser
    }

    /// The rows of the buffer that start with the prompt or its blank twin
    /// and carry the editing fill somewhere: the rows of the active field.
    fn field_rows(buffer: &Buffer, styles: &Styles) -> Vec<Vec<Cell>> {
        let fill = styles.field_editing().bg;
        let width = usize::from(buffer.area.width);
        buffer
            .content()
            .chunks(width)
            .filter(|row| row.iter().any(|cell| Some(cell.bg) == fill))
            .map(<[Cell]>::to_vec)
            .collect()
    }

    /// Cells 2..=38 filled; the prompt (0, 1) and the margin (39) are not.
    fn assert_filled(row: &[Cell], styles: &Styles) {
        let fill = styles.field_editing().bg;
        for (column, cell) in row.iter().enumerate() {
            let expected = (2..=38).contains(&column);
            assert_eq!(Some(cell.bg) == fill, expected, "column {column}");
        }
    }

    fn drawn(chooser: &mut Chooser, styles: &Styles) -> Vec<Vec<Cell>> {
        let buffer = draw_chooser(WIDTH, 12, chooser, styles);
        field_rows(&buffer, styles)
    }

    #[test]
    fn an_empty_field_is_filled_after_the_prompt_to_the_last_text_cell() {
        let styles = Styles::new(false);
        let rows = drawn(&mut form(ChooserField::text("a")), &styles);
        assert_eq!(rows.len(), 1);
        assert_filled(&rows[0], &styles);
    }

    #[test]
    fn a_short_text_is_filled_behind_and_after_it() {
        let styles = Styles::new(false);
        let mut chooser = form(ChooserField::text("a"));
        type_text(&mut chooser, "abc");
        let rows = drawn(&mut chooser, &styles);
        assert_eq!(rows.len(), 1);
        assert_filled(&rows[0], &styles);
    }

    #[test]
    fn every_row_of_a_multiline_or_wrapped_field_is_filled() {
        let styles = Styles::new(false);
        let mut chooser = form(ChooserField::multiline("a"));
        type_text(&mut chooser, "a");
        key(&mut chooser, KeyCode::Char('j'), KeyModifiers::CONTROL);
        key(&mut chooser, KeyCode::Char('j'), KeyModifiers::CONTROL);
        type_text(&mut chooser, "b");
        let rows = drawn(&mut chooser, &styles);
        assert_eq!(rows.len(), 3);
        rows.iter().for_each(|row| assert_filled(row, &styles));

        let mut chooser = form(ChooserField::multiline("a"));
        type_text(&mut chooser, &"x".repeat(100));
        let rows = drawn(&mut chooser, &styles);
        assert!(rows.len() >= 3);
        rows.iter().for_each(|row| assert_filled(row, &styles));
    }

    #[test]
    fn a_select_and_a_number_are_filled_the_same_way() {
        let styles = Styles::new(false);
        let select = ChooserField::select("m", vec!["a".into(), "b".into()]);
        for field in [select, ChooserField::integer("n")] {
            let rows = drawn(&mut form(field), &styles);
            assert_eq!(rows.len(), 1);
            assert_filled(&rows[0], &styles);
        }
    }

    #[test]
    fn a_field_with_suggestions_is_filled_like_text_and_lists_nothing() {
        let styles = Styles::new(false);
        let mut chooser = form(ChooserField::suggest(
            "branch",
            vec!["main".into(), "develop".into(), "feature/x".into()],
        ));
        let rows = drawn(&mut chooser, &styles);
        assert_eq!(rows.len(), 1, "only the field itself carries the fill");
        assert_filled(&rows[0], &styles);
        let drawn_screen = screen(&draw_chooser(WIDTH, 12, &mut chooser, &styles));
        assert!(
            !drawn_screen.contains("develop") && !drawn_screen.contains("feature/x"),
            "{drawn_screen}"
        );
    }

    #[test]
    fn a_field_with_suggestions_has_no_fill_without_the_focus_and_no_list() {
        let styles = Styles::new(false);
        let mut chooser = form(ChooserField::suggest("branch", vec!["main".into()]));
        let buffer = draw_chooser_focused(WIDTH, 12, &mut chooser, &styles, false);
        let fill = styles.field_editing().bg;
        assert!(buffer.content().iter().all(|cell| Some(cell.bg) != fill));
        assert!(!screen(&buffer).contains("main"), "{}", screen(&buffer));
    }

    #[test]
    fn the_cursor_stays_the_only_reversed_cell() {
        let styles = Styles::new(false);
        let mut chooser = form(ChooserField::text("a"));
        type_text(&mut chooser, "abc");
        let buffer = draw_chooser(WIDTH, 12, &mut chooser, &styles);
        let reversed = buffer
            .content()
            .iter()
            .filter(|cell| cell.modifier.contains(Modifier::REVERSED))
            .count();
        assert_eq!(reversed, 1);
    }

    #[test]
    fn without_colour_no_cell_has_a_fill() {
        let styles = Styles::new(true);
        let mut chooser = form(ChooserField::text("a"));
        let buffer = draw_chooser(WIDTH, 12, &mut chooser, &styles);
        let editing = Styles::new(false).field_editing().bg;
        assert!(buffer.content().iter().all(|cell| Some(cell.bg) != editing));
    }

    #[test]
    fn a_very_narrow_area_does_not_panic() {
        let styles = Styles::new(false);
        let mut chooser = form(ChooserField::text("a"));
        type_text(&mut chooser, "abcdef");
        for width in 1..=4 {
            draw_chooser(width, 8, &mut chooser, &styles);
        }
    }

    #[test]
    fn the_short_field_in_the_bar_is_filled_to_its_whole_place() {
        let styles = Styles::new(false);
        let mut chooser = Chooser::new(vec![ChooserItem::new("go", "Start.")
            .with_field(ChooserField::text("ab"))
            .with_field(ChooserField::text("cd"))
            .with_field(ChooserField::multiline("long"))]);
        key(&mut chooser, KeyCode::Tab, KeyModifiers::NONE);
        let buffer = draw_chooser(80, 12, &mut chooser, &styles);
        let fill = styles.field_editing().bg;
        let filled: Vec<usize> = buffer
            .content()
            .chunks(80)
            .flat_map(|row| {
                row.iter()
                    .enumerate()
                    .filter(|(_, cell)| Some(cell.bg) == fill)
                    .map(|(column, _)| column)
                    .collect::<Vec<_>>()
            })
            .collect();
        assert!(!filled.is_empty());
        // "ab: " is 4 cells plus the cursor space: the place is 5 cells wide.
        assert!(filled.len() >= 5, "filled {filled:?}");
    }
}

/// A form of inputs draws its fields one under the other, and the field being
/// edited has the editing fill over the whole of its rectangle.
mod stacked_form {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use narsor::tui::input_form::{branch_field_name, repository_field_name};

    const WIDTH: u16 = 40;

    /// The form is drawn by its own layout, as the new task form does.
    fn draw_chooser(width: u16, height: u16, chooser: &mut Chooser, styles: &Styles) -> Buffer {
        draw_form(width, height, chooser, styles)
    }

    fn draw_chooser_focused(
        width: u16,
        height: u16,
        chooser: &mut Chooser,
        styles: &Styles,
        focused: bool,
    ) -> Buffer {
        draw(width, height, |frame| {
            narsor::tui::task_app::new_task::render_chooser(
                frame,
                Rect::new(0, 0, width, height),
                chooser,
                styles,
                focused,
            )
        })
    }

    fn press(chooser: &mut Chooser, code: KeyCode) {
        chooser.on_key(KeyEvent::new(code, KeyModifiers::NONE));
    }

    fn entered(fields: Vec<ChooserField>) -> Chooser {
        let item = fields
            .into_iter()
            .fold(ChooserItem::new("go", "Start."), ChooserItem::with_field);
        let mut chooser = Chooser::new(vec![item]).with_inputs_layout();
        chooser.enter_fields();
        chooser
    }

    fn standard() -> Vec<ChooserField> {
        vec![
            ChooserField::text("Ticket"),
            ChooserField::text("Title"),
            ChooserField::text("Repo"),
            ChooserField::multiline("Description").required(),
        ]
    }

    fn filled(buffer: &Buffer, row: usize, styles: &Styles) -> Vec<bool> {
        let width = usize::from(buffer.area.width);
        let fill = styles.field_editing().bg;
        buffer.content()[row * width..(row + 1) * width]
            .iter()
            .map(|cell| Some(cell.bg) == fill)
            .collect()
    }

    fn spot(buffer: &Buffer, needle: &str) -> (u16, u16) {
        let rows = rows(buffer);
        let row = row_of(&rows, needle, buffer);
        let column = rows[row][..rows[row].find(needle).unwrap()].chars().count();
        (row as u16, u16::try_from(column).unwrap())
    }

    fn type_text(chooser: &mut Chooser, text: &str) {
        for character in text.chars() {
            press(chooser, KeyCode::Char(character));
        }
    }

    /// A repository and the branch field that follows it.
    fn repository_and_branch(branch: &str) -> Vec<ChooserField> {
        vec![
            ChooserField::text("Ticket"),
            ChooserField::select(
                repository_field_name("repo"),
                vec!["acme/web".into(), "acme/api".into()],
            )
            .labelled("Repozytorium"),
            ChooserField::suggest(branch_field_name("repo"), vec!["main".into()])
                .starting_from(branch),
            ChooserField::multiline("Description"),
        ]
    }

    fn row_of(rows: &[String], needle: &str, buffer: &Buffer) -> usize {
        rows.iter()
            .position(|row| row.contains(needle))
            .unwrap_or_else(|| panic!("{needle}:\n{}", screen(buffer)))
    }

    #[test]
    fn a_repository_and_its_branch_share_one_row_under_one_header() {
        let styles = Styles::new(false);
        let mut chooser = entered(repository_and_branch("main"));
        let buffer = draw_chooser(WIDTH, 20, &mut chooser, &styles);
        let rows = rows(&buffer);
        let header = row_of(&rows, "Repozytorium", &buffer);
        let value = row_of(&rows, "‹ acme/web ›", &buffer);
        assert_eq!(value, header + 1, "{}", screen(&buffer));
        assert!(rows[value].contains("branch: main"), "{}", screen(&buffer));
        assert!(
            rows[value + 1].trim().is_empty() || rows[value + 1].starts_with("Description"),
            "no suggestion row under it:\n{}",
            screen(&buffer)
        );
        assert!(!screen(&buffer).contains(&branch_field_name("repo")));
    }

    #[test]
    fn the_branch_box_is_filled_from_its_label_to_one_cell_before_the_edge_only_with_the_focus() {
        let styles = Styles::new(false);
        for focus_steps in [0, 1, 2] {
            let mut chooser = entered(repository_and_branch("main"));
            for _ in 0..focus_steps {
                press(&mut chooser, KeyCode::Down);
            }
            let buffer = draw_chooser(WIDTH, 20, &mut chooser, &styles);
            let rows = rows(&buffer);
            let value = row_of(&rows, "branch: ", &buffer);
            let start = rows[value].find("branch: ").unwrap();
            let box_start = rows[value][..start].chars().count() + "branch: ".chars().count();
            let cells = filled(&buffer, value, &styles);
            let width = usize::from(WIDTH);
            if focus_steps == 2 {
                assert!(
                    cells[box_start..width - 1].iter().all(|&on| on),
                    "{cells:?}\n{}",
                    screen(&buffer)
                );
                assert!(!cells[width - 1], "a gap at the edge");
                assert!(!cells[box_start - 1], "the label has no fill");
            } else {
                assert!(
                    !cells[box_start..].iter().any(|&on| on),
                    "no fill without the focus (focus {focus_steps}):\n{}",
                    screen(&buffer)
                );
            }
        }
    }

    #[test]
    fn the_branch_takes_the_focus_after_the_repository_with_its_cursor_and_label() {
        let styles = Styles::new(false);
        let mut chooser = entered(repository_and_branch("main"));
        press(&mut chooser, KeyCode::Down);
        let repository = draw_chooser(WIDTH, 20, &mut chooser, &styles);
        let reversed = |buffer: &Buffer| {
            buffer
                .content()
                .iter()
                .filter(|cell| cell.modifier.contains(Modifier::REVERSED))
                .count()
        };
        assert_eq!(reversed(&repository), 0, "a select has no cursor");
        let (y, x) = spot(&repository, "‹ acme/web ›");
        assert_eq!(Some(repository[(x, y)].bg), styles.field_editing().bg);

        press(&mut chooser, KeyCode::Down);
        let branch = draw_chooser(WIDTH, 20, &mut chooser, &styles);
        assert_eq!(reversed(&branch), 1, "{}", screen(&branch));
        let (y, x) = spot(&branch, "branch:");
        assert_eq!(
            cell_at(&branch, x, y).1,
            Color::Cyan,
            "the label is focused"
        );
        type_text(&mut chooser, "-x");
        let typed = screen(&draw_chooser(WIDTH, 20, &mut chooser, &styles));
        assert!(typed.contains("branch: main-x"), "{typed}");
    }

    #[test]
    fn a_long_branch_scrolls_to_keep_the_cursor_in_its_box() {
        let styles = Styles::new(false);
        let long = format!("feature/{}end", "x".repeat(60));
        let mut chooser = entered(repository_and_branch(&long));
        press(&mut chooser, KeyCode::Down);
        press(&mut chooser, KeyCode::Down);
        press(&mut chooser, KeyCode::End);
        let buffer = draw_chooser(WIDTH, 20, &mut chooser, &styles);
        let rows = rows(&buffer);
        let value = row_of(&rows, "branch: ", &buffer);
        assert!(rows[value].contains("xend"), "{}", screen(&buffer));
        assert!(!rows[value].contains("feature/"), "{}", screen(&buffer));
        let cursor = buffer.content()[value * usize::from(WIDTH)..(value + 1) * usize::from(WIDTH)]
            .iter()
            .position(|cell| cell.modifier.contains(Modifier::REVERSED));
        assert_eq!(cursor, Some(usize::from(WIDTH) - 2), "{}", screen(&buffer));
    }

    #[test]
    fn a_long_repository_id_is_cut_and_the_branch_stays_in_view() {
        let styles = Styles::new(false);
        let long = format!("acme/{}", "x".repeat(60));
        let mut chooser = entered(vec![
            ChooserField::select(repository_field_name("repo"), vec![long.clone()])
                .labelled("Repozytorium"),
            ChooserField::suggest(branch_field_name("repo"), Vec::new()).starting_from("main"),
        ]);
        press(&mut chooser, KeyCode::Down);
        type_text(&mut chooser, "-x");
        let buffer = draw_chooser(WIDTH, 12, &mut chooser, &styles);
        let rows = rows(&buffer);
        let value = row_of(&rows, "branch: main-x", &buffer);
        assert!(
            rows[value].contains("…"),
            "the id is cut: {}",
            screen(&buffer)
        );
        assert!(!rows[value].contains(&long), "{}", screen(&buffer));
        let reversed = buffer.content()
            [value * usize::from(WIDTH)..(value + 1) * usize::from(WIDTH)]
            .iter()
            .filter(|cell| cell.modifier.contains(Modifier::REVERSED))
            .count();
        assert_eq!(reversed, 1, "the cursor is in view:\n{}", screen(&buffer));
    }

    #[test]
    fn without_colour_the_branch_box_has_no_fill_and_no_underline() {
        let styles = Styles::new(true);
        let mut chooser = entered(repository_and_branch("main"));
        press(&mut chooser, KeyCode::Down);
        press(&mut chooser, KeyCode::Down);
        let buffer = draw_chooser(WIDTH, 20, &mut chooser, &styles);
        assert!(buffer.content().iter().all(|cell| cell.bg == Color::Reset));
        assert!(!buffer
            .content()
            .iter()
            .any(|cell| cell.modifier.contains(Modifier::UNDERLINED)));
        assert!(screen(&buffer).contains("branch: main"));
    }

    #[test]
    fn every_field_is_in_its_own_row_in_the_order_of_declaration() {
        let mut chooser = entered(standard());
        let buffer = draw_chooser(WIDTH, 20, &mut chooser, &Styles::new(false));
        let rows = rows(&buffer);
        let at = |needle: &str| {
            let found: Vec<usize> = (0..rows.len())
                .filter(|&row| rows[row].contains(needle))
                .collect();
            assert_eq!(found.len(), 1, "{needle}:\n{}", screen(&buffer));
            found[0]
        };
        let (ticket, title, repo, text) =
            (at("Ticket"), at("Title"), at("Repo"), at("Description"));
        assert!(ticket < title && title < repo && repo < text);
        // The value is under its label.
        for label in [ticket, title, repo, text] {
            assert!(rows[label + 1].starts_with('>'), "{}", screen(&buffer));
        }
    }

    #[test]
    fn the_empty_main_field_is_filled_over_its_whole_rectangle() {
        let styles = Styles::new(false);
        let mut chooser = entered(standard());
        for _ in 0..3 {
            press(&mut chooser, KeyCode::Down);
        }
        let buffer = draw_chooser(WIDTH, 30, &mut chooser, &styles);
        let header = rows(&buffer)
            .iter()
            .position(|row| row.contains("Description"))
            .unwrap();
        // From the row under the header to the last row of the area.
        let area_end = rows(&buffer).len() - 1;
        let filled_rows: Vec<usize> = (header + 1..area_end)
            .filter(|&row| filled(&buffer, row, &styles).iter().any(|&on| on))
            .collect();
        assert!(filled_rows.len() >= 10, "{}", screen(&buffer));
        let first = filled_rows[0];
        assert_eq!(first, header + 1);
        assert!(filled_rows.windows(2).all(|pair| pair[1] == pair[0] + 1));
        for row in filled_rows {
            let cells = filled(&buffer, row, &styles);
            assert!(
                cells[2..usize::from(WIDTH) - 2].iter().all(|&on| on),
                "row {row}"
            );
            assert!(!cells[0] && !cells[1], "the prompt has no fill");
        }
    }

    #[test]
    fn a_field_without_the_focus_has_no_fill_and_no_colour_has_none_at_all() {
        let mut chooser = entered(standard());
        let fill = Styles::new(false).field_editing().bg;
        let buffer = draw_chooser_focused(WIDTH, 20, &mut chooser, &Styles::new(false), false);
        assert!(buffer.content().iter().all(|cell| Some(cell.bg) != fill));
        let buffer = draw_chooser(WIDTH, 20, &mut chooser, &Styles::new(true));
        assert!(buffer.content().iter().all(|cell| cell.bg == Color::Reset));
    }

    #[test]
    fn a_short_field_in_edit_is_filled_to_the_last_text_cell_of_its_row() {
        let styles = Styles::new(false);
        let mut chooser = entered(standard());
        press(&mut chooser, KeyCode::Down);
        let buffer = draw_chooser(WIDTH, 20, &mut chooser, &styles);
        let label = rows(&buffer)
            .iter()
            .position(|row| row.contains("Title"))
            .unwrap();
        assert!(!filled(&buffer, label, &styles).iter().any(|&on| on));
        let cells = filled(&buffer, label + 1, &styles);
        assert!(!cells[0] && !cells[1], "the prompt has no fill");
        // The fill ends one cell before the edge: the free column.
        assert!(cells[2..usize::from(WIDTH) - 1].iter().all(|&on| on));
        assert!(!cells[usize::from(WIDTH) - 1]);
    }

    #[test]
    fn a_form_without_a_text_field_says_so_under_the_short_ones() {
        let mut chooser = entered(vec![
            ChooserField::text("Ticket"),
            ChooserField::text("Repo"),
        ]);
        let buffer = draw_chooser(WIDTH, 12, &mut chooser, &Styles::new(false));
        let rows = rows(&buffer);
        let last = rows.iter().position(|row| row.contains("Repo")).unwrap();
        assert!(
            rows[last + 2].contains("no text field"),
            "{}",
            screen(&buffer)
        );
    }

    #[test]
    fn a_low_area_scrolls_to_keep_the_focused_short_field_in_view() {
        let mut chooser = entered(vec![
            ChooserField::text("pierwsze"),
            ChooserField::text("drugie"),
            ChooserField::text("trzecie"),
            ChooserField::text("czwarte"),
            ChooserField::multiline("Description"),
        ]);
        for _ in 0..3 {
            press(&mut chooser, KeyCode::Down);
        }
        let buffer = draw_chooser(WIDTH, 8, &mut chooser, &Styles::new(false));
        assert!(screen(&buffer).contains("czwarte"), "{}", screen(&buffer));
    }

    #[test]
    fn a_header_has_the_label_the_marks_and_the_description() {
        let mut chooser = entered(vec![ChooserField::text("ticket")
            .labelled("Ticket")
            .required()
            .described("numer zadania w Jirze")]);
        let buffer = draw_chooser(60, 12, &mut chooser, &Styles::new(false));
        let screen = screen(&buffer);
        assert!(
            screen.contains("Ticket (required) · numer zadania w Jirze"),
            "{screen}"
        );
        assert!(
            !screen.contains("ticket"),
            "the name is not drawn:\n{screen}"
        );
    }

    #[test]
    fn a_description_longer_than_the_row_is_cut_and_the_label_stays_whole() {
        let mut chooser = entered(vec![ChooserField::text("Title")
            .required()
            .described("opis, który nie zmieści się w jednym wierszu tego okna")]);
        let buffer = draw_chooser(30, 12, &mut chooser, &Styles::new(false));
        let screen = screen(&buffer);
        let header = screen
            .lines()
            .find(|row| row.contains("Title"))
            .unwrap_or_else(|| panic!("{screen}"));
        assert!(header.contains("Title (required) · "), "{header}");
        assert!(header.contains('…'), "{header}");
    }

    #[test]
    fn a_label_narrower_than_the_area_does_not_panic() {
        for width in 1..=12 {
            let mut chooser = entered(vec![ChooserField::text("Repozytorium")
                .required()
                .described("opis")]);
            draw_chooser(width, 8, &mut chooser, &Styles::new(false));
        }
    }

    #[test]
    fn a_complaint_is_drawn_under_the_value_of_its_field() {
        let mut chooser = entered(vec![
            ChooserField::text("Ticket").required(),
            ChooserField::text("Title"),
            ChooserField::multiline("Description"),
        ]);
        press(&mut chooser, KeyCode::Enter);
        let buffer = draw_chooser(WIDTH, 20, &mut chooser, &Styles::new(false));
        let rows = rows(&buffer);
        let label = rows.iter().position(|row| row.contains("Ticket")).unwrap();
        let next = rows.iter().position(|row| row.contains("Title")).unwrap();
        assert!(rows[label + 1].starts_with('>'), "{}", screen(&buffer));
        if next > label + 2 {
            assert!(rows[label + 2].contains('✗'), "{}", screen(&buffer));
        }
    }

    #[test]
    fn with_the_keys_on_the_list_the_form_draws_no_fields() {
        let item = standard()
            .into_iter()
            .fold(ChooserItem::new("go", "Start."), ChooserItem::with_field);
        let mut chooser = Chooser::new(vec![item]).with_inputs_layout();
        let buffer = draw_chooser(WIDTH, 20, &mut chooser, &Styles::new(false));
        let screen = screen(&buffer);
        for label in ["Ticket", "Title", "Repo"] {
            assert!(!screen.contains(label), "{label}:\n{screen}");
        }
        assert!(screen.contains("go"), "{screen}");
    }

    #[test]
    fn the_inputs_of_a_workflow_are_drawn_under_their_labels_and_keep_their_names() {
        use crate::task_app_support::workflow_input;
        use narsor::tui::input_form::workflow_input_fields;
        use narsor_engine::domain::ParamType;
        let inputs = vec![
            workflow_input("ticket_id", ParamType::String, false, None),
            workflow_input("description", ParamType::Text, true, None),
            workflow_input("custom_input", ParamType::String, false, None),
        ];
        let fields = workflow_input_fields(&inputs);
        let labels: Vec<&str> = fields.iter().map(ChooserField::label).collect();
        assert_eq!(labels, ["ticket_id", "Description", "custom_input"]);
        let names: Vec<&str> = fields.iter().map(|field| field.name.as_str()).collect();
        assert_eq!(names, ["ticket_id", "description", "custom_input"]);
        let mut chooser = entered(fields);
        let screen = screen(&draw_chooser(WIDTH, 20, &mut chooser, &Styles::new(false)));
        assert!(screen.contains("Description (required)"), "{screen}");
        assert!(!screen.contains("description"), "{screen}");
    }

    #[test]
    fn a_workspace_is_a_repository_and_its_branch_on_one_row_under_its_name() {
        use crate::task_app_support::workspace;
        use narsor::tui::input_form::workspace_fields;
        let mut code = workspace("code", Some("jojo"));
        code.description = Some("kod zmiany".to_string());
        let fields = workspace_fields(
            &[code],
            &[crate::task_app_support::repository(
                "acme/web",
                "https://example.com/web.git",
            )],
        );
        let labels: Vec<&str> = fields.iter().map(ChooserField::label).collect();
        assert_eq!(labels, ["code", "code · branch"]);
        let names: Vec<&str> = fields.iter().map(|field| field.name.as_str()).collect();
        assert_eq!(names, ["code · repository", "code · branch"]);
        assert!(fields[0].required);
        assert_eq!(
            fields[0].description.as_deref(),
            Some("repository · kod zmiany")
        );
        assert_eq!(fields[1].value(), "jojo");
        let mut chooser = entered(fields);
        let screen = screen(&draw_chooser(WIDTH, 20, &mut chooser, &Styles::new(false)));
        assert!(screen.contains("> ‹ acme/web ›"), "{screen}");
        assert!(screen.contains("jojo"), "{screen}");
    }

    #[test]
    fn a_very_narrow_area_does_not_panic() {
        for width in 1..=4 {
            let mut chooser = entered(standard());
            draw_chooser(width, 12, &mut chooser, &Styles::new(false));
            press(&mut chooser, KeyCode::Down);
            draw_chooser(width, 12, &mut chooser, &Styles::new(false));
        }
    }
}

/// A workflow choice in *Conversation* is a block with its own background (or
/// reversed without colour) from the content column to the right edge; the
/// bar's two columns and every other entry stay as they are.
mod workflow_choice_render {
    use super::*;

    use narsor::tui::selection::PREFIX_WIDTH;
    use narsor::tui::style::Role;
    use narsor::tui::task_app::tabs::conversation::{self, AttemptRead, Attempts, Conversation};
    use narsor::tui::transcript::{
        DisplayMode, TranscriptEntry, TranscriptEntryId, TranscriptPresentation,
    };
    use narsor_engine::domain::Event;
    use narsor_engine::engine::{ConversationState, PositionStatus};

    use crate::task_app_support::{agent_chose, conductor_chose, entered, human_chose, position};

    /// An agent message with `text`, as the step's recorded conversation.
    fn message(text: &str) -> TranscriptEntry {
        TranscriptEntry::new(
            TranscriptEntryId::from("m"),
            vec![text.to_string()],
            b"{}".to_vec(),
        )
        .with_header("AGENT · claude")
        .with_presentation(TranscriptPresentation::Agent)
    }

    /// *Conversation* of step `brainstorm` with `messages`, then `choices`.
    fn conversation(messages: Vec<TranscriptEntry>, choices: Vec<Event>) -> Conversation {
        let mut step = position("brainstorm", PositionStatus::Succeeded);
        step.conversation = ConversationState::Recorded;
        let next_entry = messages.len() as u64;
        let mut attempts = Attempts::default();
        attempts.apply(
            "act-brainstorm",
            1,
            0,
            Ok(AttemptRead {
                entries: messages,
                next_entry,
                closed: true,
                truncated_tail: false,
                complete: true,
                no_record: false,
                source: narsor_engine::controller_protocol::ExecutionEventsSource::Runner,
                recorded_at: None,
            }),
        );
        let mut events = vec![entered(1, "brainstorm")];
        events.extend(choices);
        let mut conversation = Conversation::new("a");
        conversation.rebuild_with_events(&[step], &attempts, &events);
        conversation
    }

    fn drawn(
        width: u16,
        height: u16,
        conversation: &mut Conversation,
        styles: &Styles,
        stale: bool,
        focused: bool,
    ) -> Buffer {
        drawn_in(
            width,
            height,
            Rect::new(0, 0, width, height),
            conversation,
            styles,
            stale,
            focused,
        )
    }

    /// `conversation` drawn into `area` of a `width` × `height` screen.
    fn drawn_in(
        width: u16,
        height: u16,
        area: Rect,
        conversation: &mut Conversation,
        styles: &Styles,
        stale: bool,
        focused: bool,
    ) -> Buffer {
        draw(width, height, |frame| {
            conversation::render(
                frame,
                area,
                styles,
                conversation,
                stale,
                focused,
                narsor::tui::task_app::tabs::activity::Glyphs {
                    moving: "⠋",
                    still: "⠿",
                },
            );
        })
    }

    /// The rows of every choice card: from a `WORKFLOW CHOICE` header to the
    /// blank row after it.
    fn choice_rows(buffer: &Buffer) -> Vec<u16> {
        let mut inside = false;
        let mut found = Vec::new();
        for (y, row) in rows(buffer).iter().enumerate() {
            if row.contains("WORKFLOW CHOICE") {
                inside = true;
            } else if row.trim().is_empty() {
                inside = false;
            }
            if inside {
                found.push(y as u16);
            }
        }
        found
    }

    fn highlighted(cell: &Cell, styles: &Styles) -> bool {
        let choice = styles.workflow_choice_background();
        match choice.bg {
            Some(bg) => cell.bg == bg,
            None => cell.modifier.contains(Modifier::REVERSED),
        }
    }

    /// Choice rows are highlighted from column 2 to the last column; their
    /// bar columns and every other row are not.
    fn assert_blocks(buffer: &Buffer, styles: &Styles) {
        assert_blocks_in(buffer, styles, buffer.area);
    }

    /// As [`assert_blocks`] for a pane drawn into `area`: the columns and rows
    /// are those of `area`, and nothing outside it is highlighted.
    fn assert_blocks_in(buffer: &Buffer, styles: &Styles, area: Rect) {
        let choice = choice_rows(buffer);
        assert!(!choice.is_empty(), "{}", screen(buffer));
        for y in 0..buffer.area.height {
            for x in 0..buffer.area.width {
                let expected = choice.contains(&y)
                    && (area.top()..area.bottom()).contains(&y)
                    && (area.x + PREFIX_WIDTH..area.right()).contains(&x);
                assert_eq!(
                    highlighted(&buffer[(x, y)], styles),
                    expected,
                    "cell ({x}, {y}):\n{}",
                    screen(buffer)
                );
            }
        }
    }

    const REASON: &str = "Dokumentu nie zapisano, bo krok nie miał dostępu do katalogu docs.";

    // AE1
    #[test]
    fn a_choice_with_a_wrapped_reason_is_one_block_to_the_right_edge() {
        let styles = Styles::new(false);
        let mut tab = conversation(
            vec![message("Piszę wymagania.")],
            vec![agent_chose(2, "requirements_drafted", Some(REASON))],
        );
        let buffer = drawn(60, 16, &mut tab, &styles, false, true);
        assert!(choice_rows(&buffer).len() >= 4, "{}", screen(&buffer));
        assert_blocks(&buffer, &styles);
    }

    // AE2
    #[test]
    fn without_colour_a_choice_is_reversed_and_nothing_has_a_colour() {
        let styles = Styles::new(true);
        let mut tab = conversation(
            vec![message("Piszę wymagania.")],
            vec![agent_chose(2, "requirements_drafted", Some(REASON))],
        );
        let buffer = drawn(60, 16, &mut tab, &styles, false, true);
        assert_blocks(&buffer, &styles);
        assert!(buffer
            .content()
            .iter()
            .all(|cell| cell.bg == Color::Reset && cell.fg == Color::Reset));
    }

    // AE3
    #[test]
    fn every_actor_has_the_same_block_and_keeps_its_header_colour() {
        let styles = Styles::new(false);
        let mut tab = conversation(
            vec![message("Piszę wymagania.")],
            vec![
                agent_chose(2, "a", None),
                conductor_chose(3, "b"),
                human_chose(4, "brainstorm", "c"),
            ],
        );
        let buffer = drawn(60, 20, &mut tab, &styles, false, true);
        assert_blocks(&buffer, &styles);
        let headers: Vec<Color> = rows(&buffer)
            .iter()
            .enumerate()
            .filter(|(_, row)| row.contains("WORKFLOW CHOICE"))
            .map(|(y, _)| buffer[(PREFIX_WIDTH, y as u16)].fg)
            .collect();
        assert_eq!(headers, [Color::Green, Color::Indexed(130), Color::Cyan]);
    }

    // AE4
    #[test]
    fn the_selection_bar_beside_a_choice_keeps_its_look() {
        for focused in [true, false] {
            let styles = Styles::new(false);
            let mut tab = conversation(
                vec![message("Piszę wymagania.")],
                vec![agent_chose(2, "requirements_drafted", None)],
            );
            let buffer = drawn(60, 16, &mut tab, &styles, false, focused);
            assert_blocks(&buffer, &styles);
            let marks = styles.selection_marks(focused);
            for y in choice_rows(&buffer) {
                let bar = &buffer[(0, y)];
                assert_eq!(bar.symbol(), marks.bar, "row {y}");
                assert_eq!(bar.fg, marks.style.fg.unwrap(), "row {y}");
                assert_eq!(bar.bg, Color::Reset, "row {y}");
            }
        }
    }

    // AE3 of the shared renderer: at 40 columns the one-line parts end with
    // an ellipsis and the prose wraps.
    #[test]
    fn narrow_one_line_parts_are_clipped_and_the_reason_wraps() {
        let styles = Styles::new(false);
        let mut tab = conversation(
            vec![message("Piszę wymagania.")],
            vec![agent_chose(
                2,
                "requirements_drafted_and_waiting_for_the_review",
                Some(REASON),
            )],
        );
        let buffer = drawn(40, 20, &mut tab, &styles, false, true);
        let text = rows(&buffer);
        let choice = text
            .iter()
            .find(|row| row.contains("chose the option"))
            .unwrap_or_else(|| panic!("{}", screen(&buffer)));
        assert!(choice.trim_end().ends_with('…'), "{}", screen(&buffer));
        assert!(!screen(&buffer).contains("review"), "{}", screen(&buffer));
        assert!(text.iter().any(|row| row.contains("dostępu")));
        assert_blocks(&buffer, &styles);
    }

    // AE5
    #[test]
    fn a_message_that_looks_like_a_choice_is_not_highlighted() {
        let styles = Styles::new(false);
        let mut tab = conversation(vec![message(r#"{"choice": "x"}"#)], Vec::new());
        let buffer = drawn(60, 12, &mut tab, &styles, false, true);
        assert!(buffer
            .content()
            .iter()
            .all(|cell| !highlighted(cell, &styles)));
    }

    #[test]
    fn a_stale_choice_keeps_its_block() {
        let styles = Styles::new(false);
        let mut tab = conversation(
            vec![message("Piszę wymagania.")],
            vec![agent_chose(2, "requirements_drafted", None)],
        );
        let buffer = drawn(60, 16, &mut tab, &styles, true, true);
        assert_blocks(&buffer, &styles);
        let done = styles.of(Role::Done).fg.unwrap();
        for y in choice_rows(&buffer) {
            for x in PREFIX_WIDTH..buffer.area.width {
                let cell = &buffer[(x, y)];
                if !cell.symbol().trim().is_empty() {
                    assert_eq!(cell.fg, done, "cell ({x}, {y}):\n{}", screen(&buffer));
                }
            }
        }
    }

    #[test]
    fn a_pane_drawn_with_an_offset_highlights_only_its_own_cells() {
        let styles = Styles::new(false);
        let mut tab = conversation(
            vec![message("Piszę wymagania.")],
            vec![agent_chose(2, "requirements_drafted", Some(REASON))],
        );
        let area = Rect::new(3, 2, 40, 10);
        let buffer = drawn_in(50, 14, area, &mut tab, &styles, false, true);
        let choice = choice_rows(&buffer);
        assert!(
            choice
                .iter()
                .all(|y| (area.top()..area.bottom()).contains(y)),
            "{}",
            screen(&buffer)
        );
        assert_blocks_in(&buffer, &styles, area);
    }

    #[test]
    fn a_pane_no_wider_than_the_bar_draws_without_a_panic() {
        let styles = Styles::new(false);
        let mut tab = conversation(
            vec![message("Piszę wymagania.")],
            vec![agent_chose(2, "requirements_drafted", Some(REASON))],
        );
        for width in 1..=PREFIX_WIDTH + 1 {
            let buffer = drawn(width, 8, &mut tab, &styles, false, true);
            let columns: Vec<u16> = (0..width)
                .filter(|&x| (0..8).any(|y| highlighted(&buffer[(x, y)], &styles)))
                .collect();
            let expected: Vec<u16> = (PREFIX_WIDTH..width).collect();
            assert_eq!(columns, expected, "width {width}:\n{}", screen(&buffer));
        }
    }

    #[test]
    fn a_choice_scrolled_partly_out_of_view_is_highlighted_only_where_visible() {
        let styles = Styles::new(false);
        let mut tab = conversation(
            vec![message("Piszę wymagania.")],
            vec![
                agent_chose(2, "requirements_drafted", Some(REASON)),
                agent_chose(3, "done", None),
            ],
        );
        // Following the end, only the tail of the first choice is visible:
        // every non-blank row is a choice row, the blank row between the two
        // cards is not. The last row is the activity row, under the text.
        let buffer = drawn(60, 6, &mut tab, &styles, false, true);
        let mut visible = rows(&buffer);
        let activity = visible.pop().unwrap();
        assert!(activity.contains("agent does not work"), "{activity}");
        assert!(
            !visible[0].contains("WORKFLOW CHOICE"),
            "{}",
            screen(&buffer)
        );
        assert!(visible.iter().any(|row| row.trim().is_empty()));
        for (y, row) in visible.iter().enumerate() {
            let choice = !row.trim().is_empty();
            for x in 0..60 {
                assert_eq!(
                    highlighted(&buffer[(x, y as u16)], &styles),
                    choice && x >= PREFIX_WIDTH,
                    "cell ({x}, {y}):\n{}",
                    screen(&buffer)
                );
            }
        }
    }

    #[test]
    fn the_raw_view_has_no_block() {
        let styles = Styles::new(false);
        let mut tab = conversation(
            vec![message("Piszę wymagania.")],
            vec![agent_chose(2, "requirements_drafted", None)],
        );
        tab.transcript_mut().set_mode(DisplayMode::Raw);
        let buffer = drawn(60, 12, &mut tab, &styles, false, true);
        assert!(buffer
            .content()
            .iter()
            .all(|cell| !highlighted(cell, &styles)));
    }
}

/// The usage limits on the right of the bottom bar and the notification on its left (U8, R10–R16, AE4–AE7).
mod task_app_usage_render {
    use super::*;

    use chrono::{DateTime, Duration as ChronoDuration, TimeZone, Utc};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use narsor::api::{ApiClient, ClientError};
    use narsor::tui::style::Role;
    use narsor::tui::task_app::notify::LIFETIME;
    use narsor::tui::task_app::{layout, TaskApp};
    use narsor_engine::domain::ExecutionStatus;
    use narsor_protocol::controller::{
        HarnessUsageResponse, HarnessUsageView, UsageLimit, UsageStatus,
    };

    use crate::task_app_support::{archived, listing, titled, with_controller, with_runner};

    /// The text of AE4.
    const AE4: &str = "claude 5h 1% ↻4h10m · 7d 90% ↻2d3h";

    fn now_utc() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 10, 31, 14, 2, 0).unwrap()
    }

    fn limit(
        window: &str,
        utilization: f64,
        in_: ChronoDuration,
        status: UsageStatus,
    ) -> UsageLimit {
        UsageLimit {
            window: window.into(),
            utilization,
            resets_at: now_utc() + in_,
            status: Some(status),
        }
    }

    fn harness(id: &str, limits: Vec<UsageLimit>) -> HarnessUsageView {
        HarnessUsageView {
            harness: id.into(),
            observed_at: now_utc(),
            received_at: now_utc(),
            limits,
        }
    }

    /// The state of AE1, `7d` in `status_7d`.
    fn claude(status_7d: UsageStatus) -> HarnessUsageView {
        harness(
            "claude-code",
            vec![
                limit(
                    "5h",
                    0.01,
                    ChronoDuration::hours(4) + ChronoDuration::minutes(10),
                    UsageStatus::Allowed,
                ),
                limit(
                    "7d",
                    0.9,
                    ChronoDuration::days(2) + ChronoDuration::hours(3),
                    status_7d,
                ),
            ],
        )
    }

    fn short(id: &str) -> HarnessUsageView {
        harness(
            id,
            vec![limit(
                "5h",
                0.12,
                ChronoDuration::hours(3),
                UsageStatus::Allowed,
            )],
        )
    }

    fn state(harnesses: Vec<HarnessUsageView>) -> Option<HarnessUsageResponse> {
        Some(HarnessUsageResponse { harnesses })
    }

    fn press(app: &mut TaskApp, code: KeyCode) {
        app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
    }

    /// Two running tasks, the list holding the keys.
    fn app() -> TaskApp {
        let mut app = TaskApp::new(
            ApiClient::new("127.0.0.1:9".parse().unwrap(), "token"),
            "local",
            None,
        );
        let running = |id: &str, rank, title: &str| {
            titled(
                with_runner(
                    with_controller(crate::task_app_support::task(id, "running", rank)),
                    ExecutionStatus::Running,
                    "edit",
                ),
                title,
            )
        };
        app.load(listing(
            vec![running("a", 1, "NAR-14"), running("b", 2, "NAR-12")],
            "c",
        ));
        app
    }

    fn render_at(app: &mut TaskApp, width: u16, styles: &Styles, now: Instant) -> Buffer {
        draw(width, 30, |frame| {
            layout::render_at(frame, app, styles, now, now_utc())
        })
    }

    fn render(app: &mut TaskApp, width: u16, styles: &Styles) -> Buffer {
        render_at(app, width, styles, Instant::now())
    }

    fn bar_row(buffer: &Buffer) -> String {
        rows(buffer).pop().expect("a bar row")
    }

    /// The cells of the bar row from the column where `needle` starts, as
    /// many as `needle` has characters.
    fn bar_cells<'a>(buffer: &'a Buffer, needle: &str) -> Vec<&'a Cell> {
        let row = bar_row(buffer);
        let byte = row
            .find(needle)
            .unwrap_or_else(|| panic!("{needle:?} is not on the bar: {row:?}"));
        let x = row[..byte].chars().count() as u16;
        let y = buffer.area.height - 1;
        (0..needle.chars().count() as u16)
            .map(|offset| &buffer[(x + offset, y)])
            .collect()
    }

    /// The bar of `app` with no usage limits: the keys alone.
    fn keys_only(app: &mut TaskApp, width: u16, styles: &Styles) -> String {
        let usage = app.harness_usage().cloned();
        app.set_harness_usage(None);
        let row = bar_row(&render(app, width, styles));
        app.set_harness_usage(usage);
        row
    }

    fn assert_usage_at_the_right_edge(buffer: &Buffer, text: &str) {
        let row = bar_row(buffer);
        assert!(
            row.ends_with(text),
            "{text:?} not at the right edge: {row:?}"
        );
    }

    /// AE4: the keys on the left, the limits at the right edge, the `7d`
    /// near its end in the warning colour.
    #[test]
    fn wide_the_bar_has_the_keys_and_the_usage_limits() {
        let styles = Styles::new(false);
        let mut app = app();
        app.set_harness_usage(state(vec![claude(UsageStatus::AllowedWarning)]));
        let keys = keys_only(&mut app, 160, &styles);
        let buffer = render(&mut app, 160, &styles);
        let row = bar_row(&buffer);
        assert_usage_at_the_right_edge(&buffer, AE4);
        let first_key: String = keys.trim_end().chars().take(12).collect();
        assert!(row.starts_with(&first_key), "{row:?} vs {keys:?}");
        let before = row.chars().count() - AE4.chars().count() - 1;
        assert_eq!(row.chars().nth(before), Some(' '), "{row:?}");

        let attention = styles.of(Role::Attention).fg;
        assert!(bar_cells(&buffer, "7d 90% ↻2d3h")
            .iter()
            .all(|cell| Some(cell.fg) == attention));
        assert!(bar_cells(&buffer, "5h 1% ↻4h10m")
            .iter()
            .all(|cell| Some(cell.fg) != attention));
    }

    #[test]
    fn a_rejected_limit_is_in_the_problem_colour() {
        let styles = Styles::new(false);
        let mut app = app();
        app.set_harness_usage(state(vec![claude(UsageStatus::Rejected)]));
        let buffer = render(&mut app, 160, &styles);
        let problem = styles.of(Role::Problem).fg;
        assert!(bar_cells(&buffer, "7d 90% ↻2d3h")
            .iter()
            .all(|cell| Some(cell.fg) == problem));
    }

    #[test]
    fn without_colour_a_warning_carries_a_sign_before_its_window() {
        let mut app = app();
        app.set_harness_usage(state(vec![claude(UsageStatus::AllowedWarning)]));
        let row = bar_row(&render(&mut app, 160, &Styles::new(true)));
        assert!(row.contains("· !7d 90%"), "{row:?}");
        assert!(!row.contains("!5h"), "{row:?}");
    }

    #[test]
    fn without_colour_a_rejection_carries_a_sign_before_its_window() {
        let mut app = app();
        app.set_harness_usage(state(vec![claude(UsageStatus::Rejected)]));
        let row = bar_row(&render(&mut app, 160, &Styles::new(true)));
        assert!(
            row.ends_with("claude 5h 1% ↻4h10m · !7d 90% ↻2d3h"),
            "{row:?}"
        );
    }

    /// AE5: the limits leave no room for a key, so the bar has only them.
    #[test]
    fn narrow_the_usage_limits_push_the_keys_out() {
        let styles = Styles::new(true);
        let mut app = app();
        app.set_harness_usage(state(vec![claude(UsageStatus::Allowed), short("codex")]));
        let text = format!("{AE4} | codex 5h 12% ↻3h0m");
        let buffer = render(&mut app, layout::MIN_WIDTH, &styles);
        assert_eq!(bar_row(&buffer).trim_start(), text);
        let y = buffer.area.height - 1;
        assert!(
            row_cells(&buffer, y, 0..layout::MIN_WIDTH)
                .all(|cell| !cell.modifier.contains(Modifier::REVERSED)),
            "no key cap: {:?}",
            bar_row(&buffer)
        );
    }

    #[test]
    fn the_last_harness_goes_whole_when_it_does_not_fit() {
        let mut app = app();
        app.set_harness_usage(state(vec![
            claude(UsageStatus::Allowed),
            short("codex"),
            short("github-copilot"),
        ]));
        let row = bar_row(&render(&mut app, layout::MIN_WIDTH, &Styles::new(false)));
        assert_eq!(row.trim_start(), format!("{AE4} | codex 5h 12% ↻3h0m"));
        assert!(!row.contains("copilot"), "{row:?}");
    }

    #[test]
    fn one_harness_longer_than_the_bar_is_cut_with_an_ellipsis() {
        let mut app = app();
        let mut long = claude(UsageStatus::Allowed);
        for window in ["30d", "1d"] {
            long.limits.push(limit(
                window,
                0.5,
                ChronoDuration::hours(5),
                UsageStatus::Allowed,
            ));
        }
        app.set_harness_usage(state(vec![long]));
        let row = bar_row(&render(&mut app, layout::MIN_WIDTH, &Styles::new(false)));
        assert_eq!(row.chars().count(), usize::from(layout::MIN_WIDTH));
        assert!(row.starts_with("claude 5h 1%"), "{row:?}");
        assert!(row.ends_with('…'), "{row:?}");
    }

    #[test]
    fn a_cut_limit_near_its_end_keeps_its_colour() {
        let styles = Styles::new(false);
        let mut app = app();
        // 40 columns of name, so the `7d` starts four columns before the end.
        let mut view = claude(UsageStatus::AllowedWarning);
        view.harness = "x".repeat(40);
        app.set_harness_usage(state(vec![view]));
        let buffer = render(&mut app, layout::MIN_WIDTH, &styles);
        let row = bar_row(&buffer);
        assert!(row.ends_with("· 7d …"), "{row:?}");
        let attention = styles.of(Role::Attention).fg;
        assert!(bar_cells(&buffer, "7d …")
            .iter()
            .all(|cell| Some(cell.fg) == attention));
    }

    /// The notification of a stream that ended, longer the longer `detail`.
    fn notify(app: &mut TaskApp, detail: &str) {
        app.on_stream(Some(Err(ClientError::Request {
            code: "bad".into(),
            message: detail.into(),
        })));
    }

    /// The notification takes the left while it is up; the limits stay on
    /// the right the whole time, and the keys come back after it.
    #[test]
    fn the_notification_takes_the_left_and_the_usage_limits_stay_on_the_right() {
        let mut app = app();
        app.set_harness_usage(state(vec![claude(UsageStatus::Allowed)]));
        notify(&mut app, "x");
        let now = Instant::now();
        let shown = bar_row(&render_at(&mut app, 160, &Styles::new(false), now));
        assert!(
            shown.starts_with("✗ event stream ended: API request rejected (bad): x"),
            "{shown:?}"
        );
        assert!(shown.ends_with(AE4), "{shown:?}");
        assert!(!shown.contains('?'), "{shown:?}");
        assert_eq!(shown.matches("claude").count(), 1, "{shown:?}");

        let gone = bar_row(&render_at(
            &mut app,
            160,
            &Styles::new(false),
            now + LIFETIME,
        ));
        assert!(gone.starts_with(" Esc menu  ? help"), "{gone:?}");
        assert!(gone.ends_with(AE4), "{gone:?}");
        assert!(!gone.contains("event stream"), "{gone:?}");
    }

    #[test]
    fn a_long_notification_fills_the_row_from_the_left_and_leaves_no_limits() {
        let styles = Styles::new(true);
        let mut app = app();
        app.set_harness_usage(state(vec![claude(UsageStatus::Allowed)]));
        let width: u16 = 100;
        let prefix = "✗ event stream ended: API request rejected (bad): ";
        let detail = "y".repeat(usize::from(width) - prefix.chars().count() - 2);
        notify(&mut app, &detail);
        let buffer = render(&mut app, width, &styles);
        let row = bar_row(&buffer);
        assert!(row.starts_with(&format!("{prefix}{detail}")), "{row:?}");
        assert!(!row.contains("claude"), "{row:?}");
        assert!(!row.trim_end().ends_with('…'), "{row:?}");
        let y = buffer.area.height - 1;
        assert!(
            row_cells(&buffer, y, 0..width).all(|cell| !cell.modifier.contains(Modifier::REVERSED)),
            "no key cap: {row:?}"
        );
    }

    /// Next to a notification the mark is whole or absent, and the limits are
    /// whole harnesses from the first or absent, in the room the notification
    /// leaves.
    #[test]
    fn beside_a_notification_the_right_side_keeps_only_whole_parts() {
        const CODEX: &str = "codex 5h 12% ↻3h0m";
        let prefix = "✗ event stream ended: API request rejected (bad): ";
        let width: u16 = 160;
        let claude_len = AE4.chars().count();
        let two = format!("{AE4} | {CODEX}");
        // (mouse on, room the right side gets after the one blank column, expected end)
        let cases: [(bool, usize, &str); 5] = [
            (true, claude_len - 1, ""),
            (true, claude_len + 3, AE4),
            (true, two.chars().count(), two.as_str()),
            (
                false,
                "mouse off [F5] ".chars().count() + 3,
                "mouse off [F5]",
            ),
            (false, "mouse off [F5] ".chars().count() - 1, ""),
        ];
        for (mouse_on, room, expected) in cases {
            let mut app = app();
            app.set_harness_usage(state(vec![claude(UsageStatus::Allowed), short("codex")]));
            if !mouse_on {
                press(&mut app, KeyCode::F(5));
            }
            let detail = "y".repeat(usize::from(width) - prefix.chars().count() - 1 - room);
            notify(&mut app, &detail);
            let row = bar_row(&render(&mut app, width, &Styles::new(true)));
            let left = format!("{prefix}{detail}");
            assert!(row.starts_with(&left), "{room}: {row:?}");
            let right = row[left.len()..].trim();
            assert_eq!(right, expected, "{room}: {row:?}");
        }
    }

    /// A notification longer than the bar, drawn into an area away from the
    /// corner at every width, is cut with `…` and stays inside the area.
    #[test]
    fn a_notification_longer_than_the_bar_is_cut_at_any_width() {
        let styles = Styles::new(false);
        let mut app = app();
        app.set_harness_usage(state(vec![claude(UsageStatus::Allowed)]));
        notify(&mut app, &"z".repeat(200));
        for width in 1..=80u16 {
            let area = Rect::new(5, 1, width, 1);
            let buffer = draw(width + 9, 3, |frame| {
                layout::render_bar(frame, area, &app, &styles, Instant::now(), now_utc())
            });
            let row = &rows(&buffer)[1];
            let inside: String = row.chars().skip(5).take(usize::from(width)).collect();
            assert!(inside.ends_with('…'), "{width}: {row:?}");
            assert!(width < 3 || inside.starts_with("✗ "), "{width}: {row:?}");
            assert!(row.chars().take(5).all(|c| c == ' '), "{width}: {row:?}");
            assert!(
                row.chars().skip(5 + usize::from(width)).all(|c| c == ' '),
                "{width}: {row:?}"
            );
            assert!(rows(&buffer)[0].trim().is_empty() && rows(&buffer)[2].trim().is_empty());
        }
    }

    /// The usage limits drawn into an area away from the corner, at every
    /// width, stay inside it.
    #[test]
    fn the_usage_limits_fit_any_shifted_area() {
        let styles = Styles::new(false);
        let mut app = app();
        app.set_harness_usage(state(vec![
            claude(UsageStatus::AllowedWarning),
            short("codex"),
        ]));
        for width in 1..=80u16 {
            let area = Rect::new(5, 1, width, 1);
            let buffer = draw(width + 9, 3, |frame| {
                layout::render_bar(frame, area, &app, &styles, Instant::now(), now_utc())
            });
            let row = &rows(&buffer)[1];
            assert!(row.chars().take(5).all(|c| c == ' '), "{width}: {row:?}");
            assert!(
                row.chars().skip(5 + usize::from(width)).all(|c| c == ' '),
                "{width}: {row:?}"
            );
            let inside: String = row.chars().skip(5).take(usize::from(width)).collect();
            assert!(
                inside.ends_with('…') || inside.ends_with("↻3h0m") || inside.ends_with("↻2d3h"),
                "{width}: {row:?}"
            );
        }
    }

    /// AE7: no state, the bar is the keys as it always was.
    #[test]
    fn without_usage_limits_the_bar_is_the_keys_alone() {
        let styles = Styles::new(false);
        let mut app = app();
        app.set_harness_usage(None);
        let row = bar_row(&render(&mut app, 160, &styles));
        let keys: String = keymap::hint_line(app.key_context(), &styles, 159)
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        assert_eq!(row, format!("{keys:<160}"));
    }

    #[test]
    fn a_reset_already_past_reads_zero_minutes() {
        let mut app = app();
        app.set_harness_usage(state(vec![harness(
            "claude-code",
            vec![limit(
                "5h",
                0.4,
                -ChronoDuration::minutes(2),
                UsageStatus::Allowed,
            )],
        )]));
        let row = bar_row(&render(&mut app, 160, &Styles::new(false)));
        assert!(row.ends_with("claude 5h 40% ↻0m"), "{row:?}");
    }

    /// R16: the bars with a fixed text show no limits.
    #[test]
    fn the_view_menu_bar_has_no_usage_limits() {
        let mut quitting = app();
        quitting.set_harness_usage(state(vec![claude(UsageStatus::Allowed)]));
        press(&mut quitting, KeyCode::Char('q'));
        let row = bar_row(&render(&mut quitting, 160, &Styles::new(false)));
        assert!(row.contains("close"), "{row:?}");
        assert!(!row.contains("claude"), "{row:?}");
    }

    /// R16: the opening screen waits for its read with a fixed bar.
    #[tokio::test]
    async fn the_opening_screen_has_no_usage_limits() {
        let mut opening = app();
        opening.set_harness_usage(state(vec![claude(UsageStatus::Allowed)]));
        let request = opening.on_key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::ALT));
        opening.dispatch(request).await;
        let row = bar_row(&render(&mut opening, 160, &Styles::new(false)));
        assert!(row.contains("back"), "{row:?}");
        assert!(!row.contains("claude"), "{row:?}");
    }

    /// R16: the views whose bar lists the keys show the limits, an overlay
    /// open or not.
    #[test]
    fn the_list_the_details_the_history_and_an_overlay_show_the_usage_limits() {
        let usage = || state(vec![claude(UsageStatus::Allowed)]);
        let shown = |app: &mut TaskApp| bar_row(&render(app, 160, &Styles::new(false)));

        let mut list = app();
        list.set_harness_usage(usage());
        assert!(list.keys_on_list());
        assert!(shown(&mut list).ends_with(AE4));

        let mut details = app();
        details.set_harness_usage(usage());
        press(&mut details, KeyCode::Enter);
        assert!(!details.keys_on_list());
        assert!(shown(&mut details).ends_with(AE4));

        let mut history = app();
        history.set_harness_usage(usage());
        history.on_key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::ALT));
        history.open_history(listing(vec![archived("old", "NAR-9", 5)], "c"));
        let screen_text = screen(&render(&mut history, 160, &Styles::new(false)));
        assert!(screen_text.contains("History"), "{screen_text}");
        assert!(shown(&mut history).ends_with(AE4));

        let mut overlay = app();
        overlay.set_harness_usage(usage());
        press(&mut overlay, KeyCode::Char('.'));
        assert!(overlay.overlay().is_some());
        assert!(shown(&mut overlay).ends_with(AE4));
    }
}

/// *State*: the rows, their markers, the time of the read and what the tab says
/// when there is no state.
mod task_app_state_render {
    use super::*;

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use narsor::api::{ApiClient, ClientError};
    use narsor::tui::task_app::{layout, DetailTab, TaskApp};
    use narsor_engine::domain::ExecutionStatus;
    use narsor_protocol::controller::{
        ConversationUnavailableReason, ExecutionEventsSource, ExecutionState,
        ExecutionStateResponse, StateSection,
    };
    use serde_json::json;

    use crate::task_app_support::{listing, task, titled, with_controller, with_runner};

    fn press(app: &mut TaskApp, code: KeyCode) {
        app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
    }

    fn draw_app(app: &mut TaskApp, width: u16, height: u16) -> String {
        screen(&draw(width, height, |frame| {
            layout::render(frame, app, &Styles::new(false), Instant::now())
        }))
    }

    fn new_app() -> TaskApp {
        TaskApp::new(
            ApiClient::new("127.0.0.1:9".parse().unwrap(), "token"),
            "local",
            None,
        )
    }

    fn opened() -> TaskApp {
        let mut app = new_app();
        let running = with_runner(
            with_controller(task("a", "running", 1)),
            ExecutionStatus::Running,
            "review",
        );
        app.load(listing(vec![titled(running, "NAR-12")], "c"));
        press(&mut app, KeyCode::Enter);
        app.detail_mut().set_tab(DetailTab::State);
        app
    }

    fn plan_state() -> ExecutionStateResponse {
        ExecutionStateResponse::Available {
            state: Box::new(ExecutionState {
                context: StateSection::Available {
                    value: json!({ "variables": { "plan": "first\nsecond\nthird" } }),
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

    #[test]
    // AE2.
    fn a_multi_line_value_shows_folded_with_the_read_time_and_enter_unfolds_it() {
        let mut app = opened();
        app.on_state_read("a", Ok(plan_state()));
        let folded = draw_app(&mut app, 130, 30);
        for expected in [
            "state from 2026-11-22 10:00:00 UTC",
            "Ctrl+R refresh",
            "› context:variables:plan: first",
            "· conductor: (no conductor state)",
        ] {
            assert!(folded.contains(expected), "{expected}:\n{folded}");
        }
        assert!(!folded.contains("second"), "{folded}");

        press(&mut app, KeyCode::Enter);
        let unfolded = draw_app(&mut app, 130, 30);
        assert!(unfolded.contains("⌄ context:variables:plan:"), "{unfolded}");
        for line in ["first", "second", "third"] {
            assert!(
                unfolded.contains(&format!("  {line}")),
                "{line}:\n{unfolded}"
            );
        }
    }

    #[test]
    fn the_tab_says_the_reader_is_starting_and_keeps_the_rows_when_a_reread_fails() {
        let mut app = opened();
        assert!(draw_app(&mut app, 130, 30).contains("reading the state…"));

        app.on_state_read(
            "a",
            Ok(ExecutionStateResponse::Unavailable {
                reason: ConversationUnavailableReason::ReaderStarting,
                message: "reader starting".to_string(),
            }),
        );
        let starting = draw_app(&mut app, 130, 30);
        assert!(starting.contains("the reader is starting"), "{starting}");

        app.on_state_read("a", Ok(plan_state()));
        app.on_state_read(
            "a",
            Err(ClientError::Degraded {
                code: "runner_timeout".to_string(),
                message: "the runner does not answer".to_string(),
                retry_after: None,
            }),
        );
        let failed = draw_app(&mut app, 130, 30);
        assert!(failed.contains("could not refresh the state"), "{failed}");
        assert!(failed.contains("context:variables:plan"), "{failed}");
        assert!(
            failed.contains("state from 2026-11-22 10:00:00 UTC"),
            "{failed}"
        );
    }
}

/// Every window drawn over the screen keeps one blank column between its
/// text and its frame, on the left and on the right, also in the narrowest
/// terminal the TUI draws its screen in.
mod popup_padding {
    use super::*;

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use narsor::api::ApiClient;
    use narsor::tui::task_app::{layout, TaskApp};
    use narsor_engine::controller_protocol::TaskSummary;
    use narsor_engine::domain::ExecutionStatus;
    use serde_json::json;

    use crate::task_app_support::{
        capabilities, catalogue, catalogue_workflow, harness_selection, listing, registry, task,
        titled, with_controller, with_panel, with_pending, with_runner, HARNESSES,
    };

    fn press(app: &mut TaskApp, code: KeyCode) {
        app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
    }

    fn typed(app: &mut TaskApp, text: &str) {
        for character in text.chars() {
            press(app, KeyCode::Char(character));
        }
    }

    fn app_with(task: TaskSummary) -> TaskApp {
        let mut app = TaskApp::new(
            ApiClient::new("127.0.0.1:9".parse().unwrap(), "token"),
            "local",
            None,
        );
        app.load(listing(vec![titled(task, "NAR-12")], "c"));
        app
    }

    fn running(status: ExecutionStatus, state: &str) -> TaskSummary {
        with_runner(with_controller(task("a", "running", 1)), status, state)
    }

    fn asking() -> TaskSummary {
        with_panel(with_pending(
            running(ExecutionStatus::InputNeeded, "review_scope"),
            json!({
                "execution_id": "exec-1",
                "state_id": "review_scope",
                "action_execution_id": "act-7",
                "instruction": "Która wersja API?",
                "fields": [{ "name": "answer", "type": "text", "required": true }],
                "continuation": "resume_agent",
                "episode": "ep-q",
                "requested_at": "2026-10-09T11:54:00Z"
            }),
        ))
    }

    /// The confirmation before a message goes to the chat.
    fn send_confirmation() -> TaskApp {
        let mut app = app_with(asking());
        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::PageDown);
        typed(&mut app, "sprawdź logi");
        press(&mut app, KeyCode::Enter);
        assert!(app.form_confirming(), "Enter asks before it sends");
        app
    }

    fn after_keys(keys: &str) -> TaskApp {
        let mut app = app_with(running(ExecutionStatus::Running, "review"));
        typed(&mut app, keys);
        app
    }

    fn harness_list() -> TaskApp {
        let mut app = after_keys("");
        app.set_harness_selection(harness_selection("claude-code", None, &HARNESSES));
        assert!(app.open_harness());
        app
    }

    /// The new task form, with the strip that names the chosen workflow.
    fn new_task_strip() -> TaskApp {
        let mut app = after_keys("");
        app.set_capabilities(capabilities(true));
        typed(&mut app, "n");
        app.open_new_task(
            catalogue(vec![catalogue_workflow(
                "fix-bug",
                "Poprawka błędu zgłoszonego w tickecie, z testem, który go odtwarza.",
                vec![],
            )]),
            registry(vec![]),
        );
        press(&mut app, KeyCode::Enter);
        app
    }

    /// The left and right columns of the frame whose top edge carries
    /// `title`, and the rows between its top and bottom edges.
    fn frame_around(buffer: &Buffer, title: &str) -> (u16, u16, Range<u16>) {
        let top = rows(buffer)
            .iter()
            .position(|row| row.contains('╭') && row.contains(title))
            .unwrap_or_else(|| panic!("no frame titled {title:?}:\n{}", screen(buffer)));
        let title_at = column_in(buffer, top, title);
        let top = u16::try_from(top).expect("a row");
        let left = (0..title_at)
            .rev()
            .find(|&x| buffer[(x, top)].symbol() == "╭")
            .expect("the top left corner");
        let right = column_of(buffer, top, title_at, "╮").expect("the top right corner");
        let bottom = (top + 1..buffer.area.height)
            .find(|&y| buffer[(left, y)].symbol() == "╰")
            .expect("the bottom left corner");
        (left, right, top + 1..bottom)
    }

    #[test]
    fn every_popup_keeps_a_blank_column_inside_both_sides_of_its_frame() {
        let cases: [(&str, fn() -> TaskApp, &str); 6] = [
            ("send confirmation", send_confirmation, "Confirmation"),
            ("help", || after_keys("?"), "Help"),
            ("view menu", || after_keys("q"), "Menu"),
            ("action menu", || after_keys("."), "Actions ·"),
            ("harness list", harness_list, "Default harness"),
            ("new task strip", new_task_strip, "fix-bug"),
        ];
        let mut touching = Vec::new();
        for (name, open, title) in cases {
            let mut app = open();
            let buffer = draw(layout::MIN_WIDTH, layout::MIN_HEIGHT, |frame| {
                layout::render(frame, &mut app, &Styles::new(true), Instant::now())
            });
            let (left, right, inside) = frame_around(&buffer, title);
            for (side, x) in [("left", left + 1), ("right", right - 1)] {
                let column: String = inside
                    .clone()
                    .map(|y| buffer[(x, y)].symbol().to_string())
                    .collect();
                if !column.trim().is_empty() {
                    touching.push(format!(
                        "{name}: the {side} column inside the frame holds {column:?}:\n{}",
                        screen(&buffer)
                    ));
                }
            }
        }
        assert!(touching.is_empty(), "{}", touching.join("\n\n"));
    }
}

/// The window of the owner's catalogue.
mod task_app_catalogue_render {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    use crate::catalogue_approval::{workflow, Computer, Instance, TempDir};
    use crate::tui_english_sweep::assert_english;
    use crate::tui_state::task_app_catalogue::{
        app_on, choose, fill, focus_actions, opened, press,
    };

    fn draw(app: &mut narsor::tui::task_app::TaskApp, width: u16, height: u16) -> String {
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

    #[tokio::test]
    async fn the_owner_can_read_everything_before_the_answer_in_a_small_terminal() {
        let root = TempDir::new();
        let instance = Instance::start(root.0.join("server")).await;
        let computer = Computer::new(&root.0, "a", instance);
        fill(&computer);
        computer.approve_all().await;
        // A script with a line that is longer than the window, a control
        // character, and more lines than rows.
        let steps: String = (0..40).map(|line| format!("# line {line}\n")).collect();
        let script = format!(
            "# {} the-end-of-it\n# \u{1b}[2Jhidden\n{steps}",
            "word ".repeat(30)
        );
        computer.write(
            "runtime/runtime-runner.yaml",
            "base: debian:trixie-slim\ncomponents: [tool]\n",
        );
        computer.write(
            "runtime/components/tool/component.yaml",
            "install: install.sh\nversion: version.sh\n",
        );
        computer.write("runtime/components/tool/install.sh", &script);
        computer.write("runtime/components/tool/version.sh", "echo 1\n");
        let mut app = app_on(&computer, None);
        opened(&mut app).await;
        let page = draw(&mut app, 80, 24);
        for expected in [
            "Catalogue",
            "Sets",
            "Approve",
            "Check for new versions",
            "Enter",
        ] {
            assert!(page.contains(expected), "{expected}:\n{page}");
        }
        // A narrow window shows the details in place of the sets.
        focus_actions(&mut app);
        let page = draw(&mut app, 80, 24);
        assert!(page.contains("▼ more") && !page.contains("Sets"), "{page}");

        assert_english("catalogue", &page);
        press(&mut app, KeyCode::Char('?'));
        let help = draw(&mut app, 100, 40);
        assert!(help.contains("pick an entry by its number"), "{help}");
        assert_english("help of the catalogue", &help);
        press(&mut app, KeyCode::Esc);

        choose(&mut app, "Approve");
        let first = draw(&mut app, 80, 24);
        assert_english("a question of the catalogue", &first);
        for expected in [
            "Approve the catalogue",
            "agree that the scripts of",
            " y ",
            "n/Esc no",
            "▼ more",
        ] {
            assert!(first.contains(expected), "{expected}:\n{first}");
        }
        let mut seen = first;
        for _ in 0..20 {
            press(&mut app, KeyCode::PageDown);
            seen.push_str(&draw(&mut app, 80, 24));
        }
        assert!(seen.contains("the-end-of-it"), "{seen}");
        assert!(seen.contains("[2Jhidden"), "{seen}");
        for line in 0..40 {
            assert!(seen.contains(&format!("# line {line} ")), "{line}:\n{seen}");
        }
        assert!(!seen.contains('\u{1b}'));
        let last = draw(&mut app, 80, 24);
        assert!(last.contains("agree that the scripts of") && !last.contains("▼ more"));
    }

    /// The buffer of one frame, with the styles of its cells.
    fn draw_buffer(
        app: &mut narsor::tui::task_app::TaskApp,
        width: u16,
        height: u16,
    ) -> ratatui::buffer::Buffer {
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
        terminal.backend().buffer().clone()
    }

    fn row_text(buffer: &ratatui::buffer::Buffer, y: u16) -> String {
        (0..buffer.area.width)
            .map(|x| buffer[(x, y)].symbol())
            .collect()
    }

    /// The background of the cells of row `y` from `from` to `to` (excluded).
    fn backgrounds(
        buffer: &ratatui::buffer::Buffer,
        y: u16,
        from: u16,
        to: u16,
    ) -> Vec<ratatui::style::Color> {
        (from..to).map(|x| buffer[(x, y)].bg).collect()
    }

    /// AE1: the name in the header, the keys in the bar.
    #[tokio::test]
    async fn the_catalogue_view_has_its_name_in_the_header_and_its_keys_in_the_bar() {
        let root = TempDir::new();
        let instance = Instance::start(root.0.join("server")).await;
        let computer = Computer::new(&root.0, "a", instance);
        fill(&computer);
        let mut app = app_on(&computer, None);
        opened(&mut app).await;

        let buffer = draw_buffer(&mut app, 100, 30);

        assert!(row_text(&buffer, 0).contains("Catalogue"));
        let bar = row_text(&buffer, 29);
        for expected in ["Esc", "menu", "Enter", "only this set", "Tab", "? help"] {
            assert!(bar.contains(expected), "{expected}: {bar}");
        }
        assert_eq!(bar.matches('?').count(), 1, "help key once: {bar}");
        let body: String = (1..29).map(|y| row_text(&buffer, y) + "\n").collect();
        assert!(!body.contains("Enter only this set"), "{body}");
    }

    /// AE3: a removed row is red, an added row is green, a context row plain,
    /// and the blank columns of the padding stay plain.
    #[tokio::test]
    async fn the_diff_rows_of_a_proposal_are_red_and_green() {
        let root = TempDir::new();
        let instance = Instance::start(root.0.join("server")).await;
        let computer = Computer::new(&root.0, "a", instance);
        fill(&computer);
        computer.approve_all().await;
        computer.write("workflows/wf.yaml", &workflow("wf", 2));
        let mut app = app_on(&computer, None);
        opened(&mut app).await;

        let buffer = draw_buffer(&mut app, 100, 40);

        let styles = narsor::tui::style::Styles::new(false);
        let (red, green) = (styles.removed_background().bg, styles.added_background().bg);
        let rows: Vec<(u16, String)> = (0..40).map(|y| (y, row_text(&buffer, y))).collect();
        let find = |sign: &str| {
            rows.iter()
                .find(|(_, row)| row.trim_start_matches(['│', ' ']).starts_with(sign))
                .unwrap_or_else(|| panic!("no row with {sign}: {rows:#?}"))
                .0
        };
        let (removed, added) = (find("- "), find("+ "));
        let context = removed - 1;
        let width = buffer.area.width;
        // The details stand right of the 28 columns of the sets, inside a
        // frame and its padding.
        let (left, right) = (28 + 2, width - 2);
        for (y, want) in [(removed, red), (added, green)] {
            let want = want.expect("a colour");
            let cells = backgrounds(&buffer, y, left, right);
            assert!(cells.iter().all(|bg| *bg == want), "row {y}: {cells:?}");
            let sides = [
                backgrounds(&buffer, y, 0, left),
                backgrounds(&buffer, y, right, width),
            ];
            assert!(sides.iter().flatten().all(|bg| *bg != want), "row {y}");
        }
        let plain = backgrounds(&buffer, context, left, right);
        assert!(plain
            .iter()
            .all(|bg| *bg != red.unwrap() && *bg != green.unwrap()));
    }

    /// AE4: blank rows around the question and its key options, and a blank
    /// column on each side.
    #[tokio::test]
    async fn an_open_question_stands_apart_from_the_text_and_the_frame() {
        let root = TempDir::new();
        let instance = Instance::start(root.0.join("server")).await;
        let computer = Computer::new(&root.0, "a", instance);
        fill(&computer);
        let mut app = app_on(&computer, None);
        opened(&mut app).await;
        choose(&mut app, "Approve");

        let buffer = draw_buffer(&mut app, 80, 24);

        let rows: Vec<String> = (0..24).map(|y| row_text(&buffer, y)).collect();
        let question = rows
            .iter()
            .position(|row| row.contains("Approve these changes"))
            .expect("the question");
        let options = rows
            .iter()
            .position(|row| row.contains("n/Esc no"))
            .expect("the key options");
        let inside = |row: &str| row.chars().skip(1).collect::<String>();
        assert!(options > question);
        let is_blank = |row: &String| {
            let chars: Vec<char> = row.chars().collect();
            chars[1..chars.len() - 1].iter().all(|c| *c == ' ')
        };
        assert!(is_blank(&rows[question - 1]), "{:#?}", rows);
        assert!(is_blank(&rows[options + 1]), "{:#?}", rows);
        assert!(rows[options + 2].contains('╰') || rows[options + 2].contains('└'));
        for row in &rows[question - 1..options + 2] {
            let chars: Vec<char> = inside(row).chars().collect();
            assert_eq!(chars[0], ' ', "{row}");
            assert_eq!(chars[chars.len() - 2], ' ', "{row}");
        }
    }

    #[tokio::test]
    async fn the_sets_show_one_mark_each_and_the_focused_frame() {
        let root = TempDir::new();
        let instance = Instance::start(root.0.join("server")).await;
        let computer = Computer::new(&root.0, "a", instance);
        fill(&computer);
        computer.approve_all().await;
        computer.write("workflows/wf.yaml", &workflow("wf", 2));
        let mut app = app_on(&computer, None);
        opened(&mut app).await;

        let on_sets = draw(&mut app, 100, 30);
        press(&mut app, KeyCode::Tab);
        let on_details = draw(&mut app, 100, 30);

        assert!(on_sets.contains("> ↑ local"), "{on_sets}");
        assert_eq!(on_sets.matches('▸').count(), 1, "{on_sets}");
        assert!(on_sets.contains("▸ Sets"), "{on_sets}");
        assert_eq!(on_details.matches('▸').count(), 1, "{on_details}");
        assert!(on_details.contains("▸ Details"), "{on_details}");
    }

    #[tokio::test]
    async fn the_view_menu_separator_follows_the_views_without_a_catalogue() {
        let api = narsor::api::ApiClient::new("127.0.0.1:9".parse().unwrap(), "token");
        let mut app = narsor::tui::task_app::TaskApp::new(api, "local", None);
        app.on_key(KeyEvent::new(KeyCode::Char('0'), KeyModifiers::ALT));

        let screen = draw(&mut app, 100, 30);

        let rows: Vec<&str> = screen.lines().collect();
        let at = |label: &str| rows.iter().position(|row| row.contains(label)).unwrap();
        assert!(!screen.contains("Catalogue"));
        assert!(rows[at("Egress") + 1].contains('─'), "{screen}");
        assert!(at("Harness") == at("Egress") + 2, "{screen}");
    }

    #[tokio::test]
    async fn the_view_menu_marks_a_catalogue_that_waits_and_the_form_says_why() {
        let root = TempDir::new();
        let instance = Instance::start(root.0.join("server")).await;
        let computer = Computer::new(&root.0, "a", instance);
        fill(&computer);
        computer.approve_all().await;
        let mut app = app_on(&computer, None);
        let marked = |app: &mut narsor::tui::task_app::TaskApp| {
            app.on_key(KeyEvent::new(KeyCode::Char('0'), KeyModifiers::ALT));
            let screen = draw(app, 100, 30);
            press(app, KeyCode::Esc);
            let row = screen.lines().find(|row| row.contains("Catalogue"));
            row.expect("the item").contains('!')
        };
        app.start_catalogue();
        app.drain_jobs().await;
        assert!(!marked(&mut app));
        computer.write("workflows/wf.yaml", &workflow("wf", 2));
        app.start_catalogue();
        app.drain_jobs().await;
        assert!(marked(&mut app));

        app.open_new_task(
            crate::task_app_support::catalogue(vec![]),
            crate::task_app_support::registry(vec![]),
        );
        let form = draw(&mut app, 100, 30);
        assert!(form.contains("without an approval"), "{form}");
    }
}
