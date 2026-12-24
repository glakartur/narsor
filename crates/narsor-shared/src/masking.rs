//! Keeps secret values out of the text a script printed, before it leaves
//! the container for the control plane.

use std::fs;
use std::path::Path;

use narsor_protocol::display::without_unsafe_chars_multiline;

/// Shortest line of a secret file that is masked on its own; a shorter one
/// (`{`, `host:`) is no secret and would mask ordinary text.
pub const MIN_MASKED_LINE: usize = 8;

/// Shortest word of a secret file that is masked on its own.
pub const MIN_MASKED_WORD: usize = 12;

/// What replaces a secret value in the output of a script.
pub const MASK: &str = "[masked]";

/// Replaces secret values in text bound for the control plane.
#[derive(Debug, Clone, Default)]
pub struct Masker {
    /// Longest first, so a secret that contains another is masked whole.
    needles: Vec<String>,
}

impl Masker {
    /// A masker of `values` (empty ones are ignored).
    pub fn new<'a>(values: impl IntoIterator<Item = &'a str>) -> Self {
        let mut masker = Self::default();
        for value in values {
            masker.add(value);
        }
        masker
    }

    /// Masks `value` too, as given and as it reads once its control
    /// characters are gone (text is cleaned before it is masked).
    pub fn add(&mut self, value: &str) {
        self.add_all([value]);
    }

    /// Masks the value of a variable too: one of several lines (a key, a
    /// JSON document) as [`Self::add_lines`] does, as a script can print one
    /// line of it.
    pub fn add_value(&mut self, value: &str) {
        if value.contains('\n') {
            self.add_lines(value);
        } else {
            self.add(value);
        }
    }

    /// Masks the file `content` too, each of its lines long enough to be a
    /// secret of its own ([`MIN_MASKED_LINE`]), and the words in them that
    /// look like a token ([`looks_like_token`]): a tool prints the line with
    /// the token or only the token, not the file. A line that is only a key
    /// ([`is_bare_key`]) holds no secret.
    pub fn add_lines(&mut self, content: &str) {
        let lines = content
            .lines()
            .flat_map(|line| [line, line.trim()])
            .filter(|line| line.trim().len() >= MIN_MASKED_LINE && !is_bare_key(line.trim()));
        let words = words_of(content).filter(|word| looks_like_token(word));
        self.add_all(
            [content, content.trim_end()]
                .into_iter()
                .chain(lines)
                .chain(words),
        );
    }

    /// Masks what `other` masks too.
    pub fn merge(&mut self, other: &Masker) {
        self.add_all(other.needles.iter().map(String::as_str));
    }

    /// Masks the content of every file of the secrets directory `dir` too. A
    /// file that cannot be read has nothing a script of this user could have
    /// printed.
    pub fn add_directory(&mut self, dir: &Path) {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            if let Ok(content) = fs::read(entry.path()) {
                self.add_value(String::from_utf8_lossy(&content).trim_end());
            }
        }
    }

    fn add_all<'a>(&mut self, values: impl IntoIterator<Item = &'a str>) {
        for value in values {
            self.needles.push(value.to_string());
            self.needles.push(without_unsafe_chars_multiline(value));
        }
        self.needles.retain(|needle| !needle.is_empty());
        self.needles
            .sort_by(|left, right| right.len().cmp(&left.len()).then(left.cmp(right)));
        self.needles.dedup();
    }

    /// The length of the longest value, in bytes.
    pub fn longest(&self) -> usize {
        self.needles.first().map_or(0, String::len)
    }

    /// `text` without control characters (line feeds stay, tabs become
    /// spaces) and with every occurrence of a value replaced by [`MASK`].
    pub fn mask(&self, text: &str) -> String {
        let mut text = without_unsafe_chars_multiline(text);
        for needle in &self.needles {
            if text.contains(needle.as_str()) {
                text = text.replace(needle.as_str(), MASK);
            }
        }
        text
    }
}

fn words_of(text: &str) -> impl Iterator<Item = &str> {
    text.split(|ch: char| ch.is_whitespace() || "\"'`,;:=@{}[]()<>".contains(ch))
}

/// Whether `line` of a secret file is only a YAML key, such as the host
/// `github.com:` of a login file: masking it would damage an address like
/// `git@github.com:team/app.git` in a script's output.
fn is_bare_key(line: &str) -> bool {
    line.ends_with(':')
        && !line.contains(char::is_whitespace)
        && !words_of(line).any(looks_like_token)
}

/// Whether a word of a secret file is taken for a credential: long enough
/// ([`MIN_MASKED_WORD`]) and with a digit. Host names, user names and keys
/// mostly have none, and masking them would damage a script's output.
fn looks_like_token(word: &str) -> bool {
    word.len() >= MIN_MASKED_WORD && word.bytes().any(|byte| byte.is_ascii_digit())
}
