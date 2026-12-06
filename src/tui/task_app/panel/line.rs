//! The waiting line: the one row the *Conductor* tab shows in place of the
//! answer panel. It says who waits for the operator and for what, and that
//! the answer is given on *Progress*; the tab itself never answers a wait.
//!
//! The line keys on the waits of the task row (`TaskSummary::attention`), as
//! the panel's entries mirror them, never on the forms the server offers: a
//! message to a working agent or the choice of an exit is not a wait.

use chrono::{DateTime, Utc};
use narsor_protocol::controller::AttentionKind;
use ratatui::text::Span;

use crate::tui::scroll::one_line;
use crate::tui::style::Role;
use crate::tui::task_app::detail::{fit_cells, short_age};

/// Where the operator answers what the line names.
const WHERE: &str = "answer on Progress";

/// Between the parts of the line.
const SEPARATOR: &str = " · ";

/// The wait the line names, and how many there are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitSummary {
    pub kind: AttentionKind,
    /// The state (step) the wait belongs to, when it has one.
    pub state: Option<String>,
    pub since: DateTime<Utc>,
    /// The task row says it waits but the content has not arrived.
    pub content_missing: bool,
    /// 1-based place of the wait named among all of them.
    pub index: usize,
    pub count: usize,
}

/// Who waits and for what, in words.
pub fn who_waits(kind: AttentionKind, content_missing: bool) -> &'static str {
    if content_missing {
        return "The task waits for you";
    }
    match kind {
        AttentionKind::Question => "The agent waits for your answer",
        AttentionKind::Approval => "The agent waits for your approval",
        AttentionKind::EntryLimit => "The workflow waits for your decision on the entry limit",
        AttentionKind::Problem => "The workflow waits for your reaction to a problem",
        AttentionKind::FailedStep => "The workflow waits for your reaction to a failed step",
        AttentionKind::ConductorProposal => "The conductor waits for your decision on its proposal",
        AttentionKind::ProvisioningFailed => "The task waits for you: provisioning failed",
        AttentionKind::Unrecognized => "The task waits for you",
    }
}

/// `?` for what asks, `!` for what is wrong.
pub fn glyph(kind: AttentionKind) -> char {
    match kind {
        AttentionKind::Question
        | AttentionKind::Approval
        | AttentionKind::EntryLimit
        | AttentionKind::ConductorProposal
        | AttentionKind::Unrecognized => '?',
        AttentionKind::Problem | AttentionKind::FailedStep | AttentionKind::ProvisioningFailed => {
            '!'
        }
    }
}

/// The colour of the line: attention for what asks, problem for what is wrong.
pub fn role(kind: AttentionKind) -> Role {
    if glyph(kind) == '?' {
        Role::Attention
    } else {
        Role::Problem
    }
}

/// The line for `summary` at the server's now `as_of`, within `width` cells:
/// `<glyph> <who waits> · <state> · <age> · n/m · answer on Progress`. When
/// it does not fit, `n/m` goes first, then the age, then the state, then the
/// place of the answer; what is left is cut with `…`.
pub fn text(summary: &WaitSummary, as_of: DateTime<Utc>, width: usize) -> String {
    let head = format!(
        "{} {}",
        glyph(summary.kind),
        who_waits(summary.kind, summary.content_missing)
    );
    let state = summary
        .state
        .as_deref()
        .map(one_line)
        .filter(|state| !state.trim().is_empty());
    let age = short_age((as_of - summary.since).num_seconds());
    let count = (summary.count > 1).then(|| format!("{}/{}", summary.index, summary.count));
    // In the order they are shown; `DROP` names the order they go in.
    let mut parts: [Option<String>; 4] = [state, Some(age), count, Some(WHERE.to_string())];
    const DROP: [usize; 4] = [2, 1, 0, 3];
    let mut dropped = DROP.iter();
    loop {
        let line = std::iter::once(head.clone())
            .chain(parts.iter().flatten().cloned())
            .collect::<Vec<_>>()
            .join(SEPARATOR);
        if Span::raw(line.as_str()).width() <= width {
            return line;
        }
        match dropped.next() {
            Some(&part) => parts[part] = None,
            None => return fit_cells(&head, width),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    fn summary(kind: AttentionKind) -> WaitSummary {
        WaitSummary {
            kind,
            state: Some("review".to_string()),
            since: now() - Duration::minutes(2),
            content_missing: false,
            index: 1,
            count: 1,
        }
    }

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-06T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn every_wait_says_who_waits_and_for_what() {
        let cases = [
            (
                AttentionKind::Question,
                false,
                "? The agent waits for your answer",
            ),
            (
                AttentionKind::Approval,
                false,
                "? The agent waits for your approval",
            ),
            (
                AttentionKind::EntryLimit,
                false,
                "? The workflow waits for your decision on the entry limit",
            ),
            (
                AttentionKind::Problem,
                false,
                "! The workflow waits for your reaction to a problem",
            ),
            (
                AttentionKind::FailedStep,
                false,
                "! The workflow waits for your reaction to a failed step",
            ),
            (
                AttentionKind::ConductorProposal,
                false,
                "? The conductor waits for your decision on its proposal",
            ),
            (
                AttentionKind::ProvisioningFailed,
                false,
                "! The task waits for you: provisioning failed",
            ),
            (
                AttentionKind::Unrecognized,
                false,
                "? The task waits for you",
            ),
            (AttentionKind::Question, true, "? The task waits for you"),
        ];
        for (kind, missing, head) in cases {
            let summary = WaitSummary {
                content_missing: missing,
                ..summary(kind)
            };
            assert_eq!(
                text(&summary, now(), 200),
                format!("{head} · review · 2m · answer on Progress"),
                "{kind:?}"
            );
        }
    }

    #[test]
    fn several_waits_are_counted_and_a_wait_without_a_state_leaves_it_out() {
        let summary = WaitSummary {
            state: None,
            index: 1,
            count: 2,
            ..summary(AttentionKind::Question)
        };
        assert_eq!(
            text(&summary, now(), 200),
            "? The agent waits for your answer · 2m · 1/2 · answer on Progress"
        );
    }

    #[test]
    fn a_narrow_line_drops_count_then_age_then_state_then_where() {
        let summary = WaitSummary {
            count: 2,
            ..summary(AttentionKind::Question)
        };
        let head = "? The agent waits for your answer";
        let cases = [
            (
                74,
                format!("{head} · review · 2m · 1/2 · answer on Progress"),
            ),
            (73, format!("{head} · review · 2m · answer on Progress")),
            (67, format!("{head} · review · answer on Progress")),
            (62, format!("{head} · answer on Progress")),
            (53, head.to_string()),
            (10, "? The age…".to_string()),
        ];
        for (width, expected) in cases {
            assert_eq!(text(&summary, now(), width), expected, "width {width}");
        }
    }
}
