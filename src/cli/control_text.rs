//! The text `narsor task history|repo|workflows|validate|capabilities` and
//! `narsor-cli usage` print: what the control plane says about old
//! executions, the repository registry, the workflow catalogue and the usage
//! limits of the harnesses' subscriptions.
//!
//! Pure functions of what the control plane returned, like
//! [`super::task_text`]. Everything in them may come from a server, a
//! runner or a workflow file, so every line goes through [`ToneLine`]
//! (terminal-unsafe characters never get into it).

use crate::controller_protocol::{
    CapabilitiesView, RepositoryView, ValidateWorkflowResponse, WorkflowInputView, WorkflowSource,
    WorkflowView,
};
use crate::domain::without_unsafe_chars;
use crate::usage_text::{percent, time_to_reset};
use chrono::{DateTime, TimeZone, Utc};
use narsor_protocol::controller::{
    HarnessUsageResponse, HarnessUsageView, UsageLimit, UsageStatus,
};
use narsor_protocol::harness::display_name;

use super::task_text::{Tone, ToneLine};

fn source_name(source: WorkflowSource) -> &'static str {
    match source {
        WorkflowSource::BuiltIn => "built-in",
        WorkflowSource::Catalog => "catalogue",
        WorkflowSource::User => "user",
    }
}

fn input_line(input: &WorkflowInputView) -> ToneLine {
    let mut text = format!(
        "    input {}: {:?} {}",
        input.name,
        input.input_type,
        if input.required {
            "required"
        } else {
            "optional"
        }
    );
    if let Some(default) = &input.default {
        text.push_str(&format!(", default {default}"));
    }
    if let Some(description) = &input.description {
        text.push_str(&format!(" — {description}"));
    }
    ToneLine::new(text, Tone::Normal)
}

/// One workflow of the catalogue: its reference, version and source, what
/// it does, its inputs, and every violation when it cannot be used.
pub fn workflow_lines(view: &WorkflowView) -> Vec<ToneLine> {
    let version = view
        .version
        .map(|version| format!(" v{version}"))
        .unwrap_or_default();
    let mut head = format!("{}{version}  [{}]", view.name, source_name(view.source));
    if view.overrides {
        head.push_str("  (hides another copy of the same name)");
    }
    if !view.valid {
        head.push_str("  INVALID");
    }
    let tone = if view.valid {
        Tone::Normal
    } else {
        Tone::Error
    };
    let mut lines = vec![ToneLine::new(head, tone)];
    if let Some(description) = &view.description {
        lines.push(ToneLine::new(format!("    {description}"), Tone::Muted));
    }
    lines.extend(view.inputs.iter().map(input_line));
    lines.extend(
        view.violations
            .iter()
            .map(|violation| ToneLine::new(format!("    violation: {violation}"), Tone::Error)),
    );
    lines
}

/// The verdict on a workflow file: the definition and its inputs when it
/// loads, every violation at once when it does not.
pub fn validation_lines(response: &ValidateWorkflowResponse) -> Vec<ToneLine> {
    let mut lines = Vec::new();
    if response.valid {
        let name = response.name.as_deref().unwrap_or("-");
        let version = response
            .version
            .map(|version| format!(" v{version}"))
            .unwrap_or_default();
        lines.push(ToneLine::new(format!("Valid: {name}{version}"), Tone::Good));
    } else {
        lines.push(ToneLine::new(
            format!("Invalid — {} violation(s):", response.violations.len()),
            Tone::Error,
        ));
    }
    lines.extend(
        response
            .violations
            .iter()
            .map(|violation| ToneLine::new(format!("  - {violation}"), Tone::Error)),
    );
    lines.extend(response.inputs.iter().map(input_line));
    lines
}

/// What the server offers, with the reason for what it does not.
pub fn capabilities_lines(view: &CapabilitiesView) -> Vec<ToneLine> {
    let yes_no = |on: bool| if on { "yes" } else { "no" };
    vec![
        ToneLine::new(
            format!("Connection:             {}", view.connection_name),
            Tone::Normal,
        ),
        ToneLine::new(
            format!(
                "Local repository paths: {}",
                yes_no(view.local_repository_paths)
            ),
            Tone::Normal,
        ),
    ]
}

/// What `narsor-cli usage` prints when the server holds no usage limits.
pub const NO_USAGE: &str = "No usage limit data.";

/// The format of a date and time in `narsor-cli usage`, to the minute.
const USAGE_TIME_FORMAT: &str = "%Y-%m-%d %H:%M";

/// The usage limits the server holds (R17, R18): one block per harness,
/// its full name, id and the time of the report; one row per limit with its
/// window, part used, status, reset time and the time left until it, in
/// aligned columns. Blocks are kept apart by an empty line. Times are shown
/// in `zone` (the local time zone for the operator); the time left counts
/// from `now`. Without a harness, the one line [`NO_USAGE`].
pub fn usage_lines<Tz: TimeZone>(
    response: &HarnessUsageResponse,
    now: DateTime<Utc>,
    zone: &Tz,
) -> Vec<ToneLine>
where
    Tz::Offset: std::fmt::Display,
{
    if response.harnesses.is_empty() {
        return vec![ToneLine::new(NO_USAGE, Tone::Muted)];
    }
    let mut lines = Vec::new();
    for (index, view) in response.harnesses.iter().enumerate() {
        if index > 0 {
            lines.push(ToneLine::new("", Tone::Normal));
        }
        lines.extend(harness_usage_lines(view, now, zone));
    }
    lines
}

fn harness_usage_lines<Tz: TimeZone>(
    view: &HarnessUsageView,
    now: DateTime<Utc>,
    zone: &Tz,
) -> Vec<ToneLine>
where
    Tz::Offset: std::fmt::Display,
{
    let window_width = view
        .limits
        .iter()
        .map(|limit| limit.window.chars().count())
        .max()
        .unwrap_or(0);
    let mut lines = vec![ToneLine::new(
        format!(
            "{} ({}), reported {}",
            display_name(&view.harness),
            view.harness,
            local_time(view.observed_at, zone)
        ),
        Tone::Normal,
    )];
    lines.extend(view.limits.iter().map(|limit| {
        ToneLine::new(
            format!(
                "  {:<window_width$}  {:>4}  {:<8}  resets {}  (in {})",
                limit.window,
                format!("{}%", percent(limit.utilization)),
                usage_status_name(limit.status),
                local_time(limit.resets_at, zone),
                time_to_reset(now, limit.resets_at)
            ),
            usage_tone(limit),
        )
    }));
    lines
}

fn local_time<Tz: TimeZone>(at: DateTime<Utc>, zone: &Tz) -> String
where
    Tz::Offset: std::fmt::Display,
{
    at.with_timezone(zone).format(USAGE_TIME_FORMAT).to_string()
}

fn usage_status_name(status: Option<UsageStatus>) -> &'static str {
    match status {
        Some(UsageStatus::Allowed) => "allowed",
        Some(UsageStatus::AllowedWarning) => "warning",
        Some(UsageStatus::Rejected) => "rejected",
        Some(UsageStatus::Unrecognized) | None => "-",
    }
}

fn usage_tone(limit: &UsageLimit) -> Tone {
    match limit.status {
        Some(UsageStatus::Rejected) => Tone::Error,
        Some(UsageStatus::AllowedWarning) => Tone::Warning,
        _ => Tone::Normal,
    }
}

/// The heading of the `narsor task repo list` table.
pub fn repository_header() -> String {
    format!(
        "{:<24} {:<10} {:<16} REMOTE",
        "ID", "PROVIDER", "DEFAULT BRANCH"
    )
}

/// One registered repository, in the columns of `narsor repo list`.
pub fn repository_row(view: &RepositoryView) -> String {
    without_unsafe_chars(&format!(
        "{:<24} {:<10} {:<16} {}",
        view.id,
        view.provider,
        view.default_branch.as_deref().unwrap_or("-"),
        view.remote
    ))
}
