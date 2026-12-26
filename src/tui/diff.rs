//! The one look of a diff in the TUI: a removed line on a red background and
//! an added line on a green one. A line keeps its `-` or `+` sign, so a diff
//! reads without colour too.
//!
//! The caller knows the kind of each row from the model
//! ([`narsor_catalog_client::LineKind`]); nothing here finds a kind by the
//! text of a row. The background is painted after the text is drawn, on the
//! cells of the rows that the caller names, so the text keeps its own colours.

use narsor_catalog_client::LineKind;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use super::style::Styles;

/// Paints the background of the removed and added rows among `kinds`, the
/// kinds of the rows that were drawn from the top of `area`, across the width
/// of `area`. A context row and a row outside `area` stay as they are.
///
/// Pass the area of the content, inside the padding of the frame: the padding
/// columns then stay blank.
pub fn paint(buffer: &mut Buffer, area: Rect, kinds: &[LineKind], styles: &Styles) {
    let area = area.intersection(buffer.area);
    for (offset, kind) in kinds.iter().take(usize::from(area.height)).enumerate() {
        let style = match kind {
            LineKind::Removed => styles.removed_background(),
            LineKind::Added => styles.added_background(),
            LineKind::Same => continue,
        };
        // `offset` is below `area.height`, which is a `u16`.
        let row = Rect::new(area.x, area.y + offset as u16, area.width, 1);
        buffer.set_style(row, style);
    }
}

#[cfg(test)]
mod tests {
    use ratatui::style::{Color, Modifier, Style};

    use super::*;

    /// A buffer where every cell is bold, so a test can see that the paint
    /// leaves the text style alone.
    fn drawn() -> Buffer {
        let mut buffer = Buffer::empty(Rect::new(0, 0, 20, 6));
        buffer.set_style(buffer.area, Style::default().add_modifier(Modifier::BOLD));
        buffer
    }

    fn backgrounds(buffer: &Buffer, y: u16) -> Vec<Color> {
        (0..20).map(|x| buffer[(x, y)].bg).collect()
    }

    #[test]
    fn paints_removed_and_added_rows_only_inside_the_area() {
        let styles = Styles::new(false);
        let mut buffer = drawn();
        let area = Rect::new(3, 1, 10, 4);
        let kinds = [
            LineKind::Removed,
            LineKind::Same,
            LineKind::Added,
            LineKind::Added,
        ];

        paint(&mut buffer, area, &kinds, &styles);

        let red = styles.removed_background().bg.unwrap();
        let green = styles.added_background().bg.unwrap();
        for (y, want) in [(1, red), (3, green), (4, green)] {
            let row = backgrounds(&buffer, y);
            assert!(row[3..13].iter().all(|bg| *bg == want), "row {y}: {row:?}");
            assert!(row[..3]
                .iter()
                .chain(&row[13..])
                .all(|bg| *bg == Color::Reset));
        }
        for y in [0, 2, 5] {
            assert!(backgrounds(&buffer, y).iter().all(|bg| *bg == Color::Reset));
        }
        assert!(buffer[(5, 1)].modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn leaves_every_row_plain_without_colour() {
        let mut buffer = drawn();

        paint(
            &mut buffer,
            Rect::new(0, 0, 20, 2),
            &[LineKind::Removed, LineKind::Added],
            &Styles::new(true),
        );

        assert!((0..2).all(|y| backgrounds(&buffer, y).iter().all(|bg| *bg == Color::Reset)));
    }
}
