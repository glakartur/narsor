//! The first line of the panel: the kinds of reply on offer, in the order
//! the server gave them, the one shown marked as the open tab of the details
//! is.

use narsor_protocol::controller::PanelFormKind;
use ratatui::text::Span;

use super::switcher::Switcher;
use crate::tui::style::{Role, Styles};

/// The columns between two titles.
const GAP: &str = "  ";

/// The name of a kind of reply on the first line of the panel. A kind this
/// client does not know gets a neutral name.
pub fn kind_title(kind: PanelFormKind) -> &'static str {
    match kind {
        PanelFormKind::Answer => "Answer",
        PanelFormKind::Chat => "Chat",
        PanelFormKind::Action => "Action",
        PanelFormKind::Permission => "Permission",
        PanelFormKind::EntryLimit => "Entry limit",
        PanelFormKind::Unrecognized => "Other",
    }
}

/// The titles of the kinds on offer in at most `width` columns: every one,
/// the shown one bold in the colour of the open tab (`focused` says which).
/// When they do not fit, only the shown one, cut with `…` if it still does
/// not fit.
pub fn kind_titles(
    switcher: &Switcher,
    styles: &Styles,
    focused: bool,
    width: usize,
) -> Vec<Span<'static>> {
    let titles: Vec<&str> = switcher
        .keys()
        .iter()
        .map(|key| kind_title(key.kind))
        .collect();
    let active = styles.selected_tab(if focused { Role::Focus } else { Role::Calm });
    let all_width = titles
        .iter()
        .map(|title| title.chars().count())
        .sum::<usize>()
        + GAP.len() * titles.len().saturating_sub(1);
    if all_width <= width {
        let mut spans = Vec::new();
        for (index, title) in titles.iter().enumerate() {
            if index > 0 {
                spans.push(Span::raw(GAP));
            }
            let style = if index == switcher.position() {
                active
            } else {
                styles.of(Role::Done)
            };
            spans.push(Span::styled(title.to_string(), style));
        }
        return spans;
    }
    let Some(title) = titles.get(switcher.position()) else {
        return Vec::new();
    };
    let shown = if title.chars().count() <= width {
        title.to_string()
    } else if width == 0 {
        String::new()
    } else {
        let mut cut: String = title.chars().take(width - 1).collect();
        cut.push('…');
        cut
    };
    vec![Span::styled(shown, active)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use narsor_protocol::controller::{PanelForm, PanelOffer};
    use ratatui::style::Modifier;

    fn switcher(kinds: &[PanelFormKind]) -> Switcher {
        let mut switcher = Switcher::default();
        switcher.sync(&PanelOffer {
            forms: kinds
                .iter()
                .map(|&kind| PanelForm {
                    kind,
                    waiting_id: None,
                    choices: Vec::new(),
                    definition: None,
                })
                .collect(),
            default: Some(0),
        });
        switcher
    }

    /// The text of each title and whether it is bold, gaps left out.
    fn titles(spans: &[Span]) -> Vec<(String, bool)> {
        spans
            .iter()
            .filter(|span| span.content.trim() != "")
            .map(|span| {
                (
                    span.content.to_string(),
                    span.style.add_modifier.contains(Modifier::BOLD),
                )
            })
            .collect()
    }

    #[test]
    fn every_kind_is_named_and_the_shown_one_is_bold_with_or_without_colour() {
        let three = [
            PanelFormKind::Answer,
            PanelFormKind::Chat,
            PanelFormKind::Action,
        ];
        for no_color in [false, true] {
            let styles = Styles::new(no_color);
            let mut kinds = switcher(&three);
            kinds.next();
            let spans = kind_titles(&kinds, &styles, true, 80);
            assert_eq!(
                titles(&spans),
                [
                    ("Answer".to_string(), false),
                    ("Chat".to_string(), true),
                    ("Action".to_string(), false),
                ],
                "no colour: {no_color}"
            );
            let text: String = spans.iter().map(|span| span.content.as_ref()).collect();
            assert!(!text.contains('/'), "{text}");
        }
    }

    #[test]
    fn a_narrow_line_keeps_only_the_shown_kind_and_cuts_it_when_needed() {
        let styles = Styles::new(false);
        let mut kinds = switcher(&[PanelFormKind::Answer, PanelFormKind::Permission]);
        kinds.next();
        let cases = [
            (18, vec![("Answer", false), ("Permission", true)]),
            (17, vec![("Permission", true)]),
            (4, vec![("Per…", true)]),
        ];
        for (width, expected) in cases {
            let expected: Vec<(String, bool)> = expected
                .into_iter()
                .map(|(title, bold)| (title.to_string(), bold))
                .collect();
            assert_eq!(
                titles(&kind_titles(&kinds, &styles, true, width)),
                expected,
                "width {width}"
            );
        }
        let one = switcher(&[PanelFormKind::Chat]);
        assert_eq!(
            titles(&kind_titles(&one, &styles, true, 80)),
            [("Chat".to_string(), true)]
        );
    }
}
