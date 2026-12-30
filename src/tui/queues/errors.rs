//! The errors of one automation of a queue: each kept error with its
//! stderr and stdout. Read only; `Esc` goes back to the queue.
//!
//! ```text
//! ╭▸ Queue mr-review · errors of github-pr ──────────────────────────╮
//! │                                                                  │
//! │  #4 check: failed, exit 3 at 2026-11-17 10:05 UTC: … · no entry  │
//! │  stderr:                                                         │
//! │    curl: (6) could not resolve host                              │
//! │  stdout: (empty)                                                 │
//! │                                                                  │
//! ╰──────────────────────────────────────────────────────────────────╯
//! ```
//!
//! The store keeps one error per level: the newest of the runs with no
//! entry, and the newest of each entry still on the queue.

use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;

use narsor_protocol::controller::{ObserverRunErrorView, QueueEntryView};

use super::super::scroll::{one_line, sanitize};
use super::super::style::{Role, Styles};
use super::detail::{error_text, QueueDetail};

/// What the level says when the automation keeps no error.
pub const NO_ERRORS: &str = "No kept errors.";

/// Why there may be none.
const NO_ERRORS_HINT: &str =
    "A successful run clears the error of its level; a failed or lost run replaces it.";

/// Which entry an error is of: the task when the entry is on the queue,
/// else the start of the entry id; `no entry` for a run with none.
fn entry_text(error: &ObserverRunErrorView, entries: &[QueueEntryView]) -> String {
    let Some(entry_id) = error.entry_id.as_deref() else {
        return "no entry".to_string();
    };
    match entries.iter().find(|entry| entry.entry_id == entry_id) {
        Some(entry) => format!("task {}", one_line(&entry.task_id)),
        None => format!(
            "entry {}",
            one_line(entry_id).chars().take(12).collect::<String>()
        ),
    }
}

/// The `label:` block of one output of an error: its lines, indented, or
/// `label: (empty)`.
fn output_lines(label: &str, text: Option<&str>, styles: &Styles) -> Vec<Line<'static>> {
    let text = sanitize(text.unwrap_or_default());
    let text = text.trim_end_matches('\n');
    if text.is_empty() {
        return vec![Line::styled(
            format!("{label}: (empty)"),
            styles.of(Role::Done),
        )];
    }
    let mut lines = vec![Line::styled(format!("{label}:"), styles.of(Role::Focus))];
    lines.extend(
        text.split('\n')
            .map(|line| Line::styled(format!("  {line}"), styles.of(Role::Calm))),
    );
    lines
}

/// The lines of the level: each error with its header, stderr and stdout.
fn error_lines(detail: &QueueDetail, styles: &Styles) -> Vec<Line<'static>> {
    let errors = detail
        .errors_automation()
        .map(|automation| automation.errors.as_slice())
        .unwrap_or_default();
    if errors.is_empty() {
        return vec![
            Line::styled(NO_ERRORS, styles.of(Role::Calm)),
            Line::styled(NO_ERRORS_HINT, styles.of(Role::Done)),
        ];
    }
    let mut lines = Vec::new();
    for (index, error) in errors.iter().enumerate() {
        if index > 0 {
            lines.push(Line::default());
        }
        lines.push(Line::styled(
            format!(
                "{} · {}",
                error_text(error),
                entry_text(error, &detail.view().entries)
            ),
            styles.of(Role::Problem),
        ));
        lines.extend(output_lines("stderr", error.stderr.as_deref(), styles));
        lines.extend(output_lines("stdout", error.stdout.as_deref(), styles));
    }
    lines
}

/// Breaks `line` into rows of at most `width` cells, at the last space
/// that fits so words stay whole, and inside a word only when the word
/// alone is wider than a row. Cells, not characters: a double-width
/// character takes two, and a row wider than the panel would be cut off.
fn word_rows(line: &str, width: usize) -> Vec<String> {
    let chars: Vec<char> = line.chars().collect();
    let mut rest = chars.as_slice();
    let mut rows = Vec::new();
    loop {
        // The first character that no longer fits in the row.
        let mut used = 0;
        let Some(past) = rest.iter().position(|&c| {
            used += Span::raw(c.to_string()).width();
            used > width
        }) else {
            break;
        };
        match rest[..=past].iter().rposition(|&c| c == ' ') {
            // A break inside the indentation would leave a blank row.
            Some(space) if rest[..space].iter().any(|&c| c != ' ') => {
                rows.push(rest[..space].iter().collect());
                rest = &rest[space + 1..];
            }
            _ => {
                // At least one character, so one wider than a row moves on.
                let cut = past.max(1);
                rows.push(rest[..cut].iter().collect());
                rest = &rest[cut..];
            }
        }
    }
    rows.push(rest.iter().collect());
    rows
}

/// Draws the errors level of `detail` into `area`, scrolled as it says.
pub fn render(
    frame: &mut Frame,
    area: Rect,
    detail: &mut QueueDetail,
    styles: &Styles,
    focused: bool,
) {
    let automation = detail
        .errors_level()
        .map(|level| one_line(&level.automation))
        .unwrap_or_default();
    let title = format!(
        " Queue {} · errors of {automation} ",
        one_line(&detail.view().queue)
    );
    let block = styles.padded(styles.panel(title, focused));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    // Wrapped here, one row per `Line`, so the scroll limit counts exactly
    // the rows that are drawn.
    let width = usize::from(inner.width).max(1);
    let rows: Vec<Line<'static>> = error_lines(detail, styles)
        .into_iter()
        .flat_map(|line| {
            let style = line.style;
            word_rows(&line.to_string(), width)
                .into_iter()
                .map(move |row| Line::styled(row, style))
        })
        .collect();
    let most = rows.len().saturating_sub(usize::from(inner.height));
    let scroll = match detail.errors_level_mut() {
        Some(level) => {
            level.scroll = level.scroll.min(most);
            level.scroll
        }
        None => 0,
    };
    frame.render_widget(
        Paragraph::new(rows).scroll((u16::try_from(scroll).unwrap_or(u16::MAX), 0)),
        inner,
    );
}
