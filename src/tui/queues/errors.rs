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
use ratatui::text::Line;
use ratatui::widgets::{Paragraph, Wrap};
use ratatui::Frame;

use narsor_protocol::controller::{ObserverRunErrorView, QueueEntryView};

use super::super::scroll::{one_line, sanitize, wrapped_rows};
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
    let lines = error_lines(detail, styles);
    let rows = wrapped_rows(
        lines.iter().map(|line| line.to_string()),
        usize::from(inner.width),
    );
    let most = rows.saturating_sub(usize::from(inner.height));
    let scroll = match detail.errors_level_mut() {
        Some(level) => {
            level.scroll = level.scroll.min(most);
            level.scroll
        }
        None => 0,
    };
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .scroll((u16::try_from(scroll).unwrap_or(u16::MAX), 0)),
        inner,
    );
}
