//! What `narsor-admin` prints. Text that comes from the cluster or from an
//! instance is written by the instance's user (an admin of their
//! namespace), so it never reaches the terminal with control characters.

/// `text` with every control character (C0, DEL, C1) replaced by a
/// visible escape: ESC becomes `\x1b`, U+009B becomes `\u{9b}`.
pub fn sanitize(text: &str) -> String {
    let mut shown = String::with_capacity(text.len());
    for ch in text.chars() {
        match u32::from(ch) {
            code @ (0x00..=0x1f | 0x7f) => shown.push_str(&format!("\\x{code:02x}")),
            code @ 0x80..=0x9f => shown.push_str(&format!("\\u{{{code:x}}}")),
            _ => shown.push(ch),
        }
    }
    shown
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_characters_are_made_visible() {
        for (input, shown) in [
            ("plain 1.4.0", "plain 1.4.0"),
            ("\u{1b}[31mred", "\\x1b[31mred"),
            ("bell\u{7}", "bell\\x07"),
            ("over\rwrite", "over\\x0dwrite"),
            ("two\nlines", "two\\x0alines"),
            ("del\u{7f}", "del\\x7f"),
            ("csi\u{9b}2J", "csi\\u{9b}2J"),
            ("zażółć", "zażółć"),
        ] {
            assert_eq!(sanitize(input), shown, "{input:?}");
        }
    }
}
