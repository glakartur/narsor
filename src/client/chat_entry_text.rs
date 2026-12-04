//! The words of the conductor's chat entries that the runner writes by
//! itself: an executed or refused operation, and a notice.
//!
//! The TUI and the CLI show the same lines. The text of an `Operation`
//! entry is a summary the runner wrote; the lines here come from its
//! `payload` (`operation`, `status`, `message`, `changes`), so they stay
//! short and exact. An entry whose payload this version does not read (an
//! older or newer runner) shows its `text` instead.
//!
//! The lines are not sanitised: the caller does that, in the way of its own
//! output.

use serde_json::Value;

use crate::conductor::{ChatAuthor, ChatEntry, ChatEntryKind};
use crate::domain::without_unsafe_chars;

/// The lines of an operation entry.
pub fn operation_lines(entry: &ChatEntry) -> Vec<String> {
    let payload = entry.payload.as_ref();
    let text = |key: &str| payload.and_then(|p| p.get(key)).and_then(Value::as_str);
    let (Some(operation), Some(status)) = (text("operation"), text("status")) else {
        return vec![entry.text.clone()];
    };
    let status = match status {
        "applied" => "applied",
        "queued" => "queued until the running step ends",
        "refused" => "refused",
        other => other,
    };
    let changes: Vec<String> = payload
        .and_then(|p| p.get("changes"))
        .and_then(Value::as_array)
        .map(|changes| changes.iter().filter_map(change_line).collect())
        .unwrap_or_default();
    if changes.is_empty() {
        return vec![
            match text("message").filter(|message| !message.is_empty()) {
                Some(message) => format!("{operation}: {status}. {message}"),
                None => format!("{operation}: {status}"),
            },
        ];
    }
    let mut lines = vec![format!("{operation}: {status}")];
    lines.extend(changes.into_iter().map(|change| format!("  {change}")));
    lines
}

/// The lines the CLI prints for one chat entry. The runner's own entries (operation,
/// notice, and a kind this version does not know) get a tag after the
/// author, and an operation shows its changes.
pub fn chat_entry_lines(entry: &ChatEntry) -> Vec<String> {
    let author = match entry.author {
        ChatAuthor::Operator => "you",
        ChatAuthor::Conductor => "conductor",
    };
    let (tag, body) = match entry.kind {
        ChatEntryKind::Operation => (" [operation]", operation_lines(entry)),
        ChatEntryKind::Notice => (" [notice]", vec![entry.text.clone()]),
        ChatEntryKind::Unknown => (" [unknown entry kind]", vec![entry.text.clone()]),
        _ => ("", vec![entry.text.clone()]),
    };
    let mut lines = body
        .iter()
        .flat_map(|line| line.lines().map(without_unsafe_chars).collect::<Vec<_>>());
    let first = lines.next().unwrap_or_default();
    let mut printed = vec![format!(
        "#{:<4} {}  {author}{tag}: {first}",
        entry.sequence,
        entry.at.to_rfc3339(),
    )];
    printed.extend(lines);
    printed
}

/// One change of a step profile or of a variable, as a line; none for a
/// change this version does not know.
fn change_line(change: &Value) -> Option<String> {
    if let Some(step) = change.get("step").and_then(Value::as_str) {
        return step_profile_line(step, change);
    }
    let variable = change.get("variable").and_then(Value::as_str)?;
    let value = |key: &str| match change.get(key) {
        None | Some(Value::Null) => "unset".to_string(),
        Some(value) => value.to_string(),
    };
    Some(format!("{variable}: {} -> {}", value("from"), value("to")))
}

/// `review: tier medium -> large (clamped to medium)`: what the step had,
/// what the conductor asked for, and where the clamp left it.
fn step_profile_line(step: &str, change: &Value) -> Option<String> {
    let clamped = change.get("clamped").and_then(Value::as_bool) == Some(true);
    let setting = |which: &str, field: &str| {
        change
            .get(which)
            .and_then(|setting| setting.get(field))
            .and_then(Value::as_str)
    };
    let parts: Vec<String> = [("model", "tier"), ("effort", "effort")]
        .into_iter()
        .filter_map(|(field, label)| {
            let from = setting("from", field);
            let to = setting("to", field);
            let asked = setting("requested", field).or(to);
            if asked == from && to == from {
                return None;
            }
            let mut part = format!(
                "{label} {} -> {}",
                from.unwrap_or("default"),
                asked.unwrap_or("default")
            );
            if clamped && to != asked {
                part.push_str(&format!(" (clamped to {})", to.unwrap_or("default")));
            }
            Some(part)
        })
        .collect();
    Some(if parts.is_empty() {
        format!("{step}: no change")
    } else {
        format!("{step}: {}", parts.join("; "))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn entry(payload: Value) -> ChatEntry {
        ChatEntry {
            id: "e1".to_string(),
            sequence: 1,
            at: chrono::Utc::now(),
            author: crate::conductor::ChatAuthor::Conductor,
            kind: crate::conductor::ChatEntryKind::Operation,
            text: "fallback text".to_string(),
            in_reply_to: None,
            payload: Some(payload),
            thread_id: None,
        }
    }

    #[test]
    fn a_clamped_step_profile_shows_what_was_asked_and_where_it_landed() {
        let lines = operation_lines(&entry(json!({
            "operation": "set_step_profile", "status": "applied", "message": "x",
            "changes": [{"step": "review", "from": {"model": "medium"},
                "to": {"model": "medium"}, "requested": {"model": "large"}, "clamped": true}]
        })));
        assert_eq!(
            lines,
            [
                "set_step_profile: applied",
                "  review: tier medium -> large (clamped to medium)"
            ]
        );
    }

    #[test]
    fn the_cli_tags_the_runners_own_entries_and_shows_an_unknown_kind_as_text() {
        let mut operation = entry(json!({
            "operation": "set_step_profile", "status": "applied", "message": "x",
            "changes": [{"step": "review", "from": {"model": "medium"},
                "to": {"model": "medium"}, "requested": {"model": "large"}, "clamped": true}]
        }));
        let mut notice = entry(Value::Null);
        notice.kind = ChatEntryKind::Notice;
        notice.text = "a new session started".to_string();
        let mut unknown = entry(Value::Null);
        unknown.kind = ChatEntryKind::Unknown;
        unknown.text = "from a newer runner".to_string();
        operation.sequence = 7;

        let operation = chat_entry_lines(&operation);
        let notice = chat_entry_lines(&notice);
        let unknown = chat_entry_lines(&unknown);

        assert!(operation[0].contains("conductor [operation]: set_step_profile: applied"));
        assert_eq!(
            operation[1],
            "  review: tier medium -> large (clamped to medium)"
        );
        assert!(notice[0].ends_with("conductor [notice]: a new session started"));
        assert!(unknown[0].ends_with("[unknown entry kind]: from a newer runner"));
    }

    #[test]
    fn variables_refusals_and_unreadable_payloads_have_a_line_each() {
        let variable = operation_lines(&entry(json!({
            "operation": "set_variables", "status": "queued", "message": "m",
            "changes": [{"variable": "limit", "from": null, "to": 3}]
        })));
        let refused = operation_lines(&entry(json!({
            "operation": "repo_clone", "status": "refused", "message": "no such repository",
            "changes": null
        })));
        let unreadable = operation_lines(&entry(json!({"something": "else"})));
        assert_eq!(
            variable,
            [
                "set_variables: queued until the running step ends",
                "  limit: unset -> 3"
            ]
        );
        assert_eq!(refused, ["repo_clone: refused. no such repository"]);
        assert_eq!(unreadable, ["fallback text"]);
    }
}
