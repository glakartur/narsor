//! The activity row: one row under the text of *Conversation*, *Progress* and
//! *Conductor* that says whether the agent works. Its glyph moves while the agent works and
//! stands still when it does not; words follow it, so the row reads without
//! colour and without motion. It is green or amber in both states, grey only
//! while the connection is lost, as the rest of the tab.

use ratatui::layout::Rect;
use ratatui::text::Line;

use crate::tui::style::{Role, Styles};

/// The glyphs of the row: the marker's frame now, and its standing frame.
#[derive(Debug, Clone, Copy)]
pub struct Glyphs {
    pub moving: &'static str,
    pub still: &'static str,
}

/// The row: the moving glyph when `works`, the standing one when not, then
/// `words`, all in `role` — [`Role::Live`] or [`Role::Attention`].
pub fn activity_line(
    styles: &Styles,
    glyphs: Glyphs,
    works: bool,
    role: Role,
    words: &str,
    stale: bool,
) -> Line<'static> {
    let glyph = if works { glyphs.moving } else { glyphs.still };
    let role = if stale { Role::Done } else { role };
    Line::styled(format!("{glyph} {words}"), styles.of(role))
}

/// The areas of a tab that has an activity row: `(content, row)`. The rows go
/// bottom-up: first the activity row, then one blank row above it, then the
/// content. The blank row is not an area: it is the gap between the two.
pub fn reserve_activity_row(area: Rect) -> (Rect, Rect) {
    let row_height = area.height.min(1);
    let row = Rect::new(area.x, area.bottom() - row_height, area.width, row_height);
    let content_height = area.height.saturating_sub(2);
    (Rect::new(area.x, area.y, area.width, content_height), row)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_go_to_the_activity_row_then_the_blank_row_then_the_content() {
        // (tab height, content rows, activity rows)
        for (height, content_rows, row_rows) in
            [(0, 0, 0), (1, 0, 1), (2, 0, 1), (3, 1, 1), (20, 18, 1)]
        {
            let area = Rect::new(4, 7, 30, height);
            let (content, row) = reserve_activity_row(area);
            assert_eq!(content.height, content_rows, "content at {height}");
            assert_eq!(row.height, row_rows, "row at {height}");
            if height >= 1 {
                assert_eq!(row.bottom(), area.bottom(), "row is last at {height}");
            }
            if height >= 3 {
                assert_eq!(row.y - content.bottom(), 1, "one blank row at {height}");
            }
            assert_eq!((content.x, content.width, row.x, row.width), (4, 30, 4, 30));
        }
    }
}
