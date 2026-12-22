//! What the end of an automation worker means, the same for its container
//! and its Pod.

use narsor_protocol::controller::EXIT_CREDENTIAL_REFUSED;

/// Why the worker's `part` ended with `code`, from what it wrote.
pub(crate) fn end_of(part: &str, code: Option<i32>, output: Option<&str>) -> String {
    if code == Some(EXIT_CREDENTIAL_REFUSED) {
        return "the server refused its credential".to_string();
    }
    let code = code.map_or_else(|| "unknown".to_string(), |code| code.to_string());
    match last_line(output) {
        Some(line) => format!("{part} ended with code {code}: {line}"),
        None => format!("{part} ended with code {code}"),
    }
}

/// The last line of `text` that says something: a panic ends with a hint
/// about backtraces, after its message.
pub(crate) fn last_line(text: Option<&str>) -> Option<&str> {
    text?
        .lines()
        .map(str::trim)
        .rfind(|line| !line.is_empty() && !line.starts_with("note: "))
}
