//! The activity row: one row under the text of *Rozmowa* and *Dyrygent* that
//! says whether the agent works. Its glyph moves while the agent works and
//! stands still when it does not; words follow it, so the row reads without
//! colour and without motion. It is green or amber in both states, grey only
//! while the connection is lost, as the rest of the tab.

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
