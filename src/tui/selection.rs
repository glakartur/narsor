//! A list with a bracket around the selected item (R7–R14).
//!
//! Most lists in the interface — the history, the step axis, and the
//! choosers — do not mark the selection with reverse video, which swallows
//! the colours of the row (R13). Their items stack directly, one under
//! another, and the selected item is bracketed: a horizontal rule in a row
//! of its own directly above it, another directly below it, and a vertical
//! bar beside each of its lines (R8). The task list uses the bar-only variant
//! so selection does not add rows. Every line keeps a two-column prefix (the
//! bar and a space, or two spaces), so content columns stay aligned.
//!
//! ```text
//!   ! ✗  Fix login              <- an item
//!        #3 · claude-code
//! ────────────────────────────  <- the rule above
//! │ ! ●  Refactor parser        <- the bar beside every line
//! │      w toku · implement
//! ────────────────────────────  <- the rule below
//!   ? ◆  Add docs
//! ```
//!
//! The history and the choosers also fill the selected item with a low
//! contrast background; the step axis of *Przebieg* does not
//! ([`render_bracketed_list_plain`]): the bracket alone marks the step.
//!
//! Bracketed selection adds two rule rows, so moving it shifts neighbours;
//! bar-only selection adds no rows. Without a bracketed selection there are
//! no rules.
//!
//! The marks are always thin: in the focus role where the keys are, in the
//! background role elsewhere ([`Styles::selection_marks`]). They do not grey
//! out when the data is stale: they say where the keys go, and the grey
//! content already says the connection is gone.
//!
//! Transcripts and *Zdarzenia* share only the left bar ([`bar_prefix`]),
//! without rules (R15, R16).

use ratatui::layout::{Position, Rect};
use ratatui::text::{Line, Span};
use ratatui::Frame;

use super::style::Styles;

/// How many columns the bar takes on the left of every line: the bar and a
/// space. Callers lay their lines out in the area's width minus this.
pub const PREFIX_WIDTH: u16 = 2;

#[derive(Clone, Copy)]
enum SelectionDecoration {
    Bracketed,
    BracketedPlain,
    Barred,
}

impl SelectionDecoration {
    const fn has_rules(self) -> bool {
        matches!(self, Self::Bracketed | Self::BracketedPlain)
    }

    const fn fills_row(self) -> bool {
        matches!(self, Self::Bracketed)
    }
}

/// The rows a bracketed list of `count` one-line items, one of them
/// selected, takes whole: a row per item and the two rules around the
/// selected one. One item takes three, the least that shows a selection with
/// its bracket; no items take none.
pub const fn bracketed_list_rows(count: usize) -> u16 {
    if count == 0 {
        0
    } else if count >= (u16::MAX - 2) as usize {
        u16::MAX
    } else {
        count as u16 + 2
    }
}

/// The two columns on the left of a line: `"│ "` when the line belongs to
/// the selected element (in the focus role when `focused`), two spaces when
/// it does not. Shared by the bracketed lists and by the transcripts, which mark
/// their selected entry with the bar alone.
pub fn bar_prefix(styles: &Styles, selected: bool, focused: bool) -> Span<'static> {
    if !selected {
        return Span::raw("  ");
    }
    let marks = styles.selection_marks(focused);
    Span::styled(format!("{} ", marks.bar), marks.style)
}

/// Draws `items` into `area` one under another, bracketing `selected`.
///
/// * `items` — each item's lines, laid out by the caller in
///   `area.width - PREFIX_WIDTH` columns and styled as the content wants to
///   look; the list adds no style of its own to them (R13). Items may differ
///   in height.
/// * `selected` — the index of the bracketed item, or `None` for a list
///   without a selection; an index past the end counts as `None`.
/// * `focused` — whether the keys are on this list: marks in the focus role,
///   in the background role otherwise (R12).
/// * `top` — the index of the first item in view, kept by the caller between
///   frames so a refresh never moves the list. It is moved only as far as it
///   takes to show the selected item with both of its rules (R11), and back
///   when the list got shorter and the end of it fits.
///
/// An area lower than the selected item and its two rules shows that item
/// alone, with the bar and without the rules. Any area, however small, is
/// safe.
pub fn render_bracketed_list(
    frame: &mut Frame,
    area: Rect,
    styles: &Styles,
    items: &[Vec<Line<'_>>],
    selected: Option<usize>,
    focused: bool,
    top: &mut usize,
) -> DrawnItems {
    let list = List {
        items,
        selected,
        focused,
    };
    render_list(
        frame,
        area,
        styles,
        list,
        top,
        SelectionDecoration::Bracketed,
    )
}

/// Draws `items` like [`render_bracketed_list`], with the same bar and rules
/// around `selected`, but without the background fill of the selected item.
/// The step axis of *Przebieg* uses it: the bracket alone marks the step.
pub fn render_bracketed_list_plain(
    frame: &mut Frame,
    area: Rect,
    styles: &Styles,
    items: &[Vec<Line<'_>>],
    selected: Option<usize>,
    focused: bool,
    top: &mut usize,
) -> DrawnItems {
    let list = List {
        items,
        selected,
        focused,
    };
    render_list(
        frame,
        area,
        styles,
        list,
        top,
        SelectionDecoration::BracketedPlain,
    )
}

/// Draws `items` one under another with only a left bar beside `selected`.
/// Unlike [`render_bracketed_list`], selection adds no rows and does not fill
/// the content background.
pub fn render_barred_list(
    frame: &mut Frame,
    area: Rect,
    styles: &Styles,
    items: &[Vec<Line<'_>>],
    selected: Option<usize>,
    focused: bool,
    top: &mut usize,
) -> DrawnItems {
    let list = List {
        items,
        selected,
        focused,
    };
    render_list(frame, area, styles, list, top, SelectionDecoration::Barred)
}

/// Where the items of a list were drawn: the screen rows each item took,
/// without the rules around the selected one. What a click on a row reaches.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DrawnItems {
    items: Vec<(usize, Rect)>,
}

impl DrawnItems {
    /// One row per item, at the line of the list each `(index, line)` gives,
    /// for a list drawn without this module and scrolled to line `top`: the
    /// lines between the items (rules) take no click.
    pub fn at_rows(area: Rect, top: usize, rows: impl IntoIterator<Item = (usize, usize)>) -> Self {
        let mut drawn = Self::default();
        let height = usize::from(area.height);
        for (index, line) in rows {
            if let Some(row) = line.checked_sub(top).filter(|&row| row < height) {
                drawn.push(index, area, row, 1);
            }
        }
        drawn
    }

    /// The index of the item drawn at `column`, `row` of the screen; `None`
    /// on a rule, below the last item or outside the list.
    pub fn item_at(&self, column: u16, row: u16) -> Option<usize> {
        let point = Position::new(column, row);
        self.items
            .iter()
            .find(|(_, rows)| rows.contains(point))
            .map(|&(index, _)| index)
    }

    fn push(&mut self, index: usize, area: Rect, first: usize, height: usize) {
        if height == 0 {
            return;
        }
        let y = area
            .y
            .saturating_add(u16::try_from(first).unwrap_or(u16::MAX));
        let height = u16::try_from(height).unwrap_or(u16::MAX);
        self.items
            .push((index, Rect::new(area.x, y, area.width, height)));
    }
}

/// What a list shows: its items, the selected one, and whether it has focus.
struct List<'a> {
    items: &'a [Vec<Line<'a>>],
    selected: Option<usize>,
    focused: bool,
}

/// How one line is marked: selected or not, and whether its list has focus.
#[derive(Clone, Copy)]
struct LineMark {
    selected: bool,
    focused: bool,
}

fn render_list(
    frame: &mut Frame,
    area: Rect,
    styles: &Styles,
    list: List<'_>,
    top: &mut usize,
    decoration: SelectionDecoration,
) -> DrawnItems {
    let List {
        items,
        selected,
        focused,
    } = list;
    let selected = selected.filter(|&index| index < items.len());
    let height = usize::from(area.height);
    let heights: Vec<usize> = items.iter().map(Vec::len).collect();
    keep_in_view(top, selected, &heights, height, decoration);
    if area.width == 0 || area.height == 0 || items.is_empty() {
        return DrawnItems::default();
    }
    let marks = styles.selection_marks(focused);
    let mut drawn = DrawnItems::default();

    if let Some(index) = selected {
        let rules = if decoration.has_rules() { 2 } else { 0 };
        if heights[index] + rules > height {
            for (row, line) in items[index].iter().take(height).enumerate() {
                let mark = LineMark {
                    selected: true,
                    focused,
                };
                draw_line(frame, area, row, styles, line, mark, decoration);
            }
            drawn.push(index, area, 0, height.min(heights[index]));
            return drawn;
        }
    }

    let mut row = 0;
    for (index, item) in items.iter().enumerate().skip(*top) {
        if row >= height {
            break;
        }
        let is_selected = selected == Some(index);
        if is_selected && decoration.has_rules() {
            draw_rule(frame, area, row, marks.rule, marks.style);
            row += 1;
        }
        let first = row;
        for line in item {
            if row >= height {
                break;
            }
            let mark = LineMark {
                selected: is_selected,
                focused,
            };
            draw_line(frame, area, row, styles, line, mark, decoration);
            row += 1;
        }
        drawn.push(index, area, first, row - first);
        if is_selected && decoration.has_rules() && row < height {
            draw_rule(frame, area, row, marks.rule, marks.style);
            row += 1;
        }
    }
    drawn
}

/// Moves `top` as little as it takes for the selected item and the rules
/// around it to be in a view `height` rows high.
fn keep_in_view(
    top: &mut usize,
    selected: Option<usize>,
    heights: &[usize],
    height: usize,
    decoration: SelectionDecoration,
) {
    *top = (*top).min(heights.len().saturating_sub(1));
    if let Some(selected) = selected {
        if selected < *top {
            *top = selected;
        }
        while *top < selected
            && rows_through(heights, *top, selected, Some(selected), decoration) > height
        {
            *top += 1;
        }
    }
    while *top > 0
        && rows_through(heights, *top - 1, heights.len() - 1, selected, decoration) <= height
    {
        *top -= 1;
    }
}

/// The rows items `first` through `last` take, with the two rules of the
/// selected item when it is among them.
fn rows_through(
    heights: &[usize],
    first: usize,
    last: usize,
    selected: Option<usize>,
    decoration: SelectionDecoration,
) -> usize {
    let rules = if decoration.has_rules()
        && selected.is_some_and(|index| (first..=last).contains(&index))
    {
        2
    } else {
        0
    };
    heights[first..=last].iter().sum::<usize>() + rules
}

/// The horizontal rule in row `row` of `area`, across its whole width.
fn draw_rule(frame: &mut Frame, area: Rect, row: usize, rule: &str, style: ratatui::style::Style) {
    let rect = Rect::new(area.x, area.y + row as u16, area.width, 1);
    frame.render_widget(
        Line::styled(rule.repeat(usize::from(area.width)), style),
        rect,
    );
}

/// One line of an item in row `row` of `area`: the prefix, then the content.
fn draw_line(
    frame: &mut Frame,
    area: Rect,
    row: usize,
    styles: &Styles,
    line: &Line<'_>,
    mark: LineMark,
    decoration: SelectionDecoration,
) {
    let LineMark { selected, focused } = mark;
    let y = area.y + row as u16;
    let prefix_width = area.width.min(PREFIX_WIDTH);
    frame.render_widget(
        Line::from(bar_prefix(styles, selected, focused)),
        Rect::new(area.x, y, prefix_width, 1),
    );
    let content_width = area.width - prefix_width;
    if content_width > 0 {
        frame.render_widget(
            line.clone(),
            Rect::new(area.x + prefix_width, y, content_width, 1),
        );
    }
    if selected && decoration.fills_row() {
        // A low contrast fill makes the selected row easier to track while
        // leaving each label's semantic foreground colour intact.
        let background = styles.selection_fill();
        for x in area.x..area.x + area.width {
            if let Some(cell) = frame.buffer_mut().cell_mut((x, y)) {
                cell.set_style(background);
            }
        }
    }
}
