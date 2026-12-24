//! The comparison of two texts line by line, for a client that shows text.

use serde::ser::SerializeStruct as _;
use serde::{Serialize, Serializer};

use crate::differences::FileDifference;
use crate::shown::Shown;

/// The largest table of the comparison. Beyond it, all old lines are shown as
/// removed and all new ones as added.
const MAX_CELLS: usize = 4_000_000;

/// What happened to a line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LineKind {
    Same,
    Removed,
    Added,
}

/// One line of a comparison.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ShownLine {
    pub kind: LineKind,
    pub text: Shown,
}

impl FileDifference {
    /// Every line of both versions, in order. Nothing is left out: the owner
    /// agrees to what they read.
    pub fn lines(&self) -> Vec<ShownLine> {
        let text = |side: &Option<Shown>| side.clone().unwrap_or_default();
        compare_lines(&text(&self.before), &text(&self.after))
    }
}

/// With the comparison, so that a browser shows the same one as the other
/// clients.
impl Serialize for FileDifference {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut json = serializer.serialize_struct("FileDifference", 5)?;
        json.serialize_field("path", &self.path)?;
        json.serialize_field("change", &self.change)?;
        json.serialize_field("is_script", &self.is_script)?;
        json.serialize_field("becomes_executable", &self.becomes_executable)?;
        json.serialize_field("lines", &self.lines())?;
        json.end()
    }
}

fn compare_lines(before: &Shown, after: &Shown) -> Vec<ShownLine> {
    // With the line break: a missing one at the end is a difference.
    let old: Vec<&str> = before.as_str().split_inclusive('\n').collect();
    let new: Vec<&str> = after.as_str().split_inclusive('\n').collect();
    let start = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let end = old[start..]
        .iter()
        .rev()
        .zip(new[start..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let (old_middle, new_middle) = (&old[start..old.len() - end], &new[start..new.len() - end]);

    let mut lines: Vec<ShownLine> = Vec::with_capacity(old.len() + new_middle.len());
    let mut push = |kind, line: &str| {
        let text = match line.strip_suffix('\n') {
            Some(line) => Shown::line(line),
            None if kind == LineKind::Same => Shown::line(line),
            None => Shown::line(format!("{line} (no line break at the end)")),
        };
        lines.push(ShownLine { kind, text });
    };
    old[..start]
        .iter()
        .for_each(|line| push(LineKind::Same, line));
    if old_middle.len().saturating_mul(new_middle.len()) > MAX_CELLS {
        old_middle
            .iter()
            .for_each(|line| push(LineKind::Removed, line));
        new_middle
            .iter()
            .for_each(|line| push(LineKind::Added, line));
    } else {
        for (kind, line) in walk(old_middle, new_middle) {
            push(kind, line);
        }
    }
    old[old.len() - end..]
        .iter()
        .for_each(|line| push(LineKind::Same, line));
    lines
}

/// The longest common subsequence, and what is around it.
fn walk<'a>(old: &[&'a str], new: &[&'a str]) -> Vec<(LineKind, &'a str)> {
    let width = new.len() + 1;
    let mut common = vec![0u32; (old.len() + 1) * width];
    for i in (0..old.len()).rev() {
        for j in (0..new.len()).rev() {
            common[i * width + j] = if old[i] == new[j] {
                common[(i + 1) * width + j + 1] + 1
            } else {
                common[(i + 1) * width + j].max(common[i * width + j + 1])
            };
        }
    }
    let (mut i, mut j, mut lines) = (0, 0, Vec::new());
    while i < old.len() || j < new.len() {
        if i < old.len() && j < new.len() && old[i] == new[j] {
            lines.push((LineKind::Same, old[i]));
            i += 1;
            j += 1;
        } else if i < old.len()
            && (j == new.len() || common[(i + 1) * width + j] >= common[i * width + j + 1])
        {
            lines.push((LineKind::Removed, old[i]));
            i += 1;
        } else {
            lines.push((LineKind::Added, new[j]));
            j += 1;
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_comparison_has_every_line_of_both_texts_in_order() {
        let compared = |before: &str, after: &str| -> Vec<String> {
            compare_lines(&Shown::text(before), &Shown::text(after))
                .iter()
                .map(|line| {
                    let sign = match line.kind {
                        LineKind::Same => ' ',
                        LineKind::Removed => '-',
                        LineKind::Added => '+',
                    };
                    format!("{sign}{}", line.text)
                })
                .collect()
        };
        assert_eq!(
            compared("a\nb\nc\nd\n", "a\nx\nc\ny\nd\n"),
            [" a", "-b", "+x", " c", "+y", " d"]
        );
        assert_eq!(compared("", "a\n\n"), ["+a", "+"]);
        assert_eq!(
            compared("a\n", "a"),
            ["-a", "+a (no line break at the end)"]
        );
        // Too large for the table: still every line.
        let large = |name: &str| -> String { (0..2100).map(|n| format!("{name}{n}\n")).collect() };
        assert_eq!(compared(&large("a"), &large("b")).len(), 4200);
    }
}
