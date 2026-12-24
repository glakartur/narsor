//! Text that is safe to show to a person.
//!
//! The owner approves what they read. A script of a catalog set, a name of a
//! file, a message of git or of the server can hold characters that hide or
//! reorder other text: an escape sequence, a carriage return, a bidi control,
//! a character without width. [`make_visible`] shows each of them as
//! `<U+001B>` and never removes anything, so that every line the owner agrees
//! to is a line they saw.
//!
//! Everything of this crate that a client displays is a [`Shown`]. It has no
//! other constructor, so a client cannot forget the step.

use std::fmt::{self, Write as _};

use serde::Serialize;

/// What happens to a line break.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LineBreaks {
    /// It stays: a text with lines.
    Keep,
    /// It becomes visible: a name or a message that has one line.
    Show,
}

/// Text without a character that a terminal or a browser could act on. A line
/// break and a tab stay in a [text](Shown::text); in a [line](Shown::line)
/// only the tab does. It is not HTML: a web page still inserts it as text.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct Shown(String);

impl Shown {
    /// A text that can have several lines, such as a script.
    pub fn text(raw: impl AsRef<str>) -> Self {
        Self(make_visible(raw.as_ref(), LineBreaks::Keep))
    }

    /// A text that belongs on one line, such as a path or a name.
    pub fn line(raw: impl AsRef<str>) -> Self {
        Self(make_visible(raw.as_ref(), LineBreaks::Show))
    }

    /// The bytes of a file. A byte that is no UTF-8 becomes `<0xFF>`.
    pub fn bytes(raw: &[u8]) -> Self {
        let mut out = String::with_capacity(raw.len());
        for chunk in raw.utf8_chunks() {
            out.push_str(&make_visible(chunk.valid(), LineBreaks::Keep));
            for byte in chunk.invalid() {
                let _ = write!(out, "<0x{byte:02X}>");
            }
        }
        Self(out)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Shown {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// `raw` with every character that is not plainly visible written as
/// `<U+XXXX>`.
fn make_visible(raw: &str, line_breaks: LineBreaks) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        let stays = match c {
            ' ' | '\t' => true,
            '\n' => line_breaks == LineBreaks::Keep,
            _ => !(c.is_control() || c.is_whitespace() || is_invisible(c)),
        };
        if stays {
            out.push(c);
        } else {
            let _ = write!(out, "<U+{:04X}>", u32::from(c));
        }
    }
    out
}

/// Whether `c` shows nothing itself or changes how its neighbours show: the
/// default-ignorable characters and the format characters (category Cf) of
/// Unicode, which include the bidi controls.
fn is_invisible(c: char) -> bool {
    matches!(u32::from(c),
        0x00AD
        | 0x034F
        | 0x0600..=0x0605
        | 0x061C
        | 0x06DD
        | 0x070F
        | 0x0890..=0x0891
        | 0x08E2
        | 0x115F..=0x1160
        | 0x17B4..=0x17B5
        | 0x180B..=0x180F
        | 0x200B..=0x200F
        | 0x202A..=0x202E
        | 0x2060..=0x206F
        | 0x3164
        | 0xFE00..=0xFE0F
        | 0xFEFF
        | 0xFFA0
        | 0xFFF0..=0xFFFB
        | 0x110BD
        | 0x110CD
        | 0x13430..=0x1343F
        | 0x1BCA0..=0x1BCA3
        | 0x1D173..=0x1D17A
        | 0xE0000..=0xE0FFF)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hiding_character_becomes_visible_and_nothing_is_removed() {
        for (raw, shown) in [
            // An escape sequence that never ends hides no later line.
            ("a\u{1b}]0;x\nrm -rf ~\n", "a<U+001B>]0;x\nrm -rf ~\n"),
            ("\u{1b}[8mevil", "<U+001B>[8mevil"),
            ("evil\rgood", "evil<U+000D>good"),
            ("\u{9b}2J", "<U+009B>2J"),
            ("a\u{202e}b\u{2066}c", "a<U+202E>b<U+2066>c"),
            ("a\u{200b}b\u{feff}c\u{ad}", "a<U+200B>b<U+FEFF>c<U+00AD>"),
            ("a\u{e0041}b\u{3164}", "a<U+E0041>b<U+3164>"),
            // Looks like a space, and is none for a shell.
            ("rm\u{a0}x\u{2028}y", "rm<U+00A0>x<U+2028>y"),
            ("\tzażółć 漢字 🙂", "\tzażółć 漢字 🙂"),
        ] {
            assert_eq!(Shown::text(raw).as_str(), shown);
        }
        assert_eq!(Shown::line("a\nb").as_str(), "a<U+000A>b");
        assert_eq!(Shown::bytes(b"a\xff\0b\n").as_str(), "a<0xFF><U+0000>b\n");
    }
}
