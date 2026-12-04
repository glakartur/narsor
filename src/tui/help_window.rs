//! The `?` help window: a centered window sized to its content, over the
//! interface, which stays visible around it (R10).
//!
//! The content comes from the key map ([`keymap::help_content`]). The "here"
//! part has a section per [`keymap::Section`], titled with the place
//! (`Przebieg — nawigacja`), the keys right-aligned in one column and the
//! descriptions left-aligned after it (R11). The "everywhere" part follows a
//! separator, as `key label` pairs packed into lines (R6). When the content is
//! taller than the area the window takes the whole height and scrolls (R12):
//! [`render`] returns what the scrolling needs ([`HelpView`]).

use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};
use ratatui::Frame;

use super::keymap::{HelpContent, HelpRow};
use super::style::{Role, Styles};

/// The narrowest window, borders and padding included, where the area allows.
pub const MIN_WIDTH: u16 = 40;
/// The widest window, borders and padding included.
pub const MAX_WIDTH: u16 = 96;
/// The columns a window takes beyond its text: two borders and the popup's
/// padding of one column on either side.
const FRAME_WIDTH: u16 = 4;
/// The gap between the key column and the descriptions.
const KEY_GAP: usize = 2;

const MORE_ABOVE: &str = " ▲ więcej ";
const MORE_BELOW: &str = " ▼ więcej ";
const EVERYWHERE: &str = "wszędzie";

/// What a drawn help needs for scrolling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HelpView {
    /// The highest offset the content can scroll to; 0 when it fits.
    pub max_scroll: u16,
    /// The content lines the window shows at once.
    pub visible: u16,
}

/// Draws `content` for the place named `place` in the middle of `area`,
/// scrolled down by `scroll` lines (clamped to what the content allows).
pub fn render(
    frame: &mut Frame,
    area: Rect,
    place: &str,
    content: &HelpContent,
    scroll: u16,
    styles: &Styles,
) -> HelpView {
    let width = window_width(content, place, area.width);
    let inner = usize::from(width.saturating_sub(FRAME_WIDTH)).max(1);
    let lines = lines(content, place, inner, styles);
    let height = u16::try_from(lines.len())
        .unwrap_or(u16::MAX)
        .saturating_add(2)
        .min(area.height);
    let visible = height.saturating_sub(2);
    // With no room for a line there is nothing to scroll to.
    let max_scroll = if visible == 0 {
        0
    } else {
        u16::try_from(lines.len())
            .unwrap_or(u16::MAX)
            .saturating_sub(visible)
    };
    let scroll = scroll.min(max_scroll);
    let window = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    );

    let mut block = styles.popup("Help", Role::Focus);
    if scroll > 0 {
        block = block.title_top(Line::from(MORE_ABOVE).right_aligned());
    }
    if scroll < max_scroll {
        block = block.title_bottom(Line::from(MORE_BELOW).right_aligned());
    }
    let shown: Vec<Line> = lines
        .into_iter()
        .skip(usize::from(scroll))
        .take(usize::from(visible))
        .collect();
    frame.render_widget(Clear, window);
    frame.render_widget(Paragraph::new(shown).block(block), window);
    HelpView {
        max_scroll,
        visible,
    }
}

/// The window's width: what the content needs, within
/// [`MIN_WIDTH`]..=[`MAX_WIDTH`] and never wider than the area.
fn window_width(content: &HelpContent, place: &str, available: u16) -> u16 {
    let keys = key_width(content);
    let rows = content
        .rows()
        .map(|row| keys + KEY_GAP + row.description.chars().count());
    let titles = content
        .here
        .iter()
        .map(|section| title(place, section.section.title()).chars().count());
    let everywhere = content
        .everywhere
        .iter()
        .map(|pair| pair_width(pair) + KEY_GAP)
        .sum::<usize>();
    let natural = rows.chain(titles).chain([everywhere]).max().unwrap_or(0);
    let natural = u16::try_from(natural)
        .unwrap_or(u16::MAX)
        .saturating_add(FRAME_WIDTH);
    natural.clamp(MIN_WIDTH, MAX_WIDTH).min(available)
}

/// The width of the key column, one for the whole "here" part.
fn key_width(content: &HelpContent) -> usize {
    content
        .rows()
        .map(|row| row.keys.chars().count())
        .max()
        .unwrap_or(0)
}

fn title(place: &str, section: &str) -> String {
    format!("{place} — {section}")
}

fn pair_width((keys, label): &(String, &str)) -> usize {
    keys.chars().count() + 1 + label.chars().count()
}

/// Every line of the help, wrapped to `width` columns.
fn lines(content: &HelpContent, place: &str, width: usize, styles: &Styles) -> Vec<Line<'static>> {
    let keys = key_width(content);
    let mut lines = Vec::new();
    for (index, section) in content.here.iter().enumerate() {
        if index > 0 {
            lines.push(Line::default());
        }
        lines.push(Line::styled(
            title(place, section.section.title()),
            styles.of(Role::Focus),
        ));
        for row in &section.rows {
            lines.extend(row_lines(row, keys, width, styles));
        }
    }
    if !content.everywhere.is_empty() {
        if !content.here.is_empty() {
            lines.push(Line::default());
            let rule = "─".repeat(width.saturating_sub(EVERYWHERE.chars().count() + 4));
            lines.push(Line::styled(
                format!("── {EVERYWHERE} {rule}"),
                styles.of(Role::Focus),
            ));
        }
        lines.extend(everywhere_lines(&content.everywhere, width, styles));
    }
    lines
}

/// One row: the keys right-aligned in their column, the description after
/// them, wrapped with its continuation under its first character.
fn row_lines(row: &HelpRow, keys: usize, width: usize, styles: &Styles) -> Vec<Line<'static>> {
    let indent = keys + KEY_GAP;
    let wrapped = wrap(&row.description, width.saturating_sub(indent).max(1));
    wrapped
        .into_iter()
        .enumerate()
        .map(|(index, text)| {
            let lead = if index == 0 {
                Span::styled(format!("{:>keys$}  ", row.keys), styles.of(Role::Focus))
            } else {
                Span::raw(" ".repeat(indent))
            };
            Line::from(vec![lead, Span::raw(text)])
        })
        .collect()
}

/// The global keys as `key label` pairs, two spaces apart; a pair never
/// breaks across lines.
fn everywhere_lines(
    pairs: &[(String, &'static str)],
    width: usize,
    styles: &Styles,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut used = 0;
    for pair in pairs {
        let needed = pair_width(pair);
        if used > 0 && used + KEY_GAP + needed > width {
            lines.push(Line::from(std::mem::take(&mut spans)));
            used = 0;
        }
        if used > 0 {
            spans.push(Span::raw(" ".repeat(KEY_GAP)));
            used += KEY_GAP;
        }
        spans.push(Span::styled(pair.0.clone(), styles.of(Role::Focus)));
        spans.push(Span::raw(format!(" {}", pair.1)));
        used += needed;
    }
    if !spans.is_empty() {
        lines.push(Line::from(spans));
    }
    lines
}

/// `text` in lines of at most `width` characters, broken between words; a
/// word longer than a line is cut.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        let mut word: Vec<char> = word.chars().collect();
        loop {
            let used = line.chars().count();
            let gap = usize::from(used > 0);
            if used + gap + word.len() <= width {
                if gap == 1 {
                    line.push(' ');
                }
                line.extend(word.iter());
                break;
            }
            if used > 0 {
                lines.push(std::mem::take(&mut line));
                continue;
            }
            let rest = word.split_off(width.min(word.len()));
            lines.push(word.iter().collect());
            word = rest;
            if word.is_empty() {
                break;
            }
        }
    }
    if !line.is_empty() || lines.is_empty() {
        lines.push(line);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::wrap;

    #[test]
    fn wrap_breaks_between_words_and_cuts_a_word_longer_than_a_line() {
        assert_eq!(wrap("one two three", 7), ["one two", "three"]);
        assert_eq!(wrap("abcdefghij", 4), ["abcd", "efgh", "ij"]);
        assert_eq!(wrap("", 4), [""]);
    }
}
