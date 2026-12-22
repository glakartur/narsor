//! What `narsor-cli catalog-set …` prints: pure functions of the server's
//! answers, so the text is tested without a server.
//!
//! Everything a set file, a repository or a fetch supplied (names,
//! descriptions, problems) is untrusted: control and invisible format
//! characters are removed before it reaches the terminal.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};

use super::task_text::age;
use crate::controller_protocol::{
    CatalogSetForgetHostKeyResponse, CatalogSetListResponse, CatalogSetView,
};
use crate::domain::without_unsafe_chars;

/// How many characters of a commit the text shows.
const SHORT_COMMIT: usize = 12;

/// `catalog-set list`: one block per set, then the problems of
/// `catalog-sets.yaml`.
pub fn catalog_set_list_output(listing: &CatalogSetListResponse, now: DateTime<Utc>) -> String {
    let mut out = String::new();
    if listing.sets.is_empty() {
        out.push_str("No catalog sets are registered (catalog-sets.yaml).\n");
    }
    for (index, set) in listing.sets.iter().enumerate() {
        if index > 0 {
            out.push('\n');
        }
        out.push_str(&set_block(set, now));
    }
    out.push_str(&registration_problems(listing));
    out
}

/// What `catalog-set forget-host-key` prints.
pub fn forget_host_key_output(answer: &CatalogSetForgetHostKeyResponse) -> String {
    let host = without_unsafe_chars(&answer.host);
    if answer.forgotten {
        format!(
            "The server forgot the SSH host key of {host}. The next update of a set on this \
             host records the key the host has now: `narsor-cli catalog-set update <PREFIX>`.\n"
        )
    } else {
        format!("The server has no SSH host key recorded for {host}. Nothing changed.\n")
    }
}

/// What `catalog-set update` prints: the requested sets as `list` shows
/// them, then one result line per set. `pending` says the command did not
/// wait (`--no-wait`) or stopped waiting.
pub fn catalog_set_update_output(
    listing: &CatalogSetListResponse,
    requested: &[String],
    before: &AttemptsBefore,
    now: DateTime<Utc>,
) -> String {
    let sets: Vec<&CatalogSetView> = requested_sets(listing, requested).collect();
    let mut out = String::new();
    if sets.is_empty() {
        out.push_str("No catalog sets are registered (catalog-sets.yaml).\n");
    }
    for (index, set) in sets.iter().enumerate() {
        if index > 0 {
            out.push('\n');
        }
        out.push_str(&set_block(set, now));
    }
    if !sets.is_empty() {
        out.push('\n');
    }
    for set in &sets {
        out.push_str(&format!("{}\n", result_line(set, before)));
    }
    out.push_str(&registration_problems(listing));
    out
}

/// The sets of `listing` whose prefix is in `requested`.
fn requested_sets<'a>(
    listing: &'a CatalogSetListResponse,
    requested: &'a [String],
) -> impl Iterator<Item = &'a CatalogSetView> {
    listing
        .sets
        .iter()
        .filter(|set| requested.contains(&set.prefix))
}

/// Whether a requested set still waits for its update or runs it.
pub fn update_pending(listing: &CatalogSetListResponse, requested: &[String]) -> bool {
    requested_sets(listing, requested).any(|set| set.requested || set.updating)
}

/// The last attempt of each requested set in the server's answer to the
/// update request. Only server times are compared with it, so the clock of
/// the client does not matter.
pub type AttemptsBefore = BTreeMap<String, Option<DateTime<Utc>>>;

/// The last attempt of each requested set of `listing`, the answer to the
/// update request.
pub fn attempts_before(listing: &CatalogSetListResponse, requested: &[String]) -> AttemptsBefore {
    requested_sets(listing, requested)
        .map(|set| (set.prefix.clone(), set.last_attempt_at))
        .collect()
}

/// The requested sets whose problems come from an attempt that ended after
/// the request: their last attempt is later than in `before`. An older
/// problem does not count.
pub fn failed_sets<'a>(
    listing: &'a CatalogSetListResponse,
    requested: &'a [String],
    before: &AttemptsBefore,
) -> Vec<&'a CatalogSetView> {
    requested_sets(listing, requested)
        .filter(|set| failed_after(set, before))
        .collect()
}

fn failed_after(set: &CatalogSetView, before: &AttemptsBefore) -> bool {
    let Some(attempt) = set.last_attempt_at else {
        return false;
    };
    !set.problems.is_empty()
        && before
            .get(&set.prefix)
            .copied()
            .flatten()
            .is_none_or(|earlier| attempt > earlier)
}

/// `team: updated to <commit>`, `team: the update failed`, or what it
/// still waits for.
fn result_line(set: &CatalogSetView, before: &AttemptsBefore) -> String {
    let prefix = without_unsafe_chars(&set.prefix);
    if set.updating {
        return format!("{prefix}: updating");
    }
    if set.requested {
        return format!("{prefix}: update requested");
    }
    if failed_after(set, before) {
        return format!("{prefix}: the update failed");
    }
    match &set.commit {
        Some(commit) => format!("{prefix}: up to date at {}", short_commit(commit)),
        None => format!("{prefix}: no copy"),
    }
}

/// One set: what it is, where it comes from, its copy, its updates and its
/// problems.
fn set_block(set: &CatalogSetView, now: DateTime<Utc>) -> String {
    let mut lines = vec![without_unsafe_chars(&set.prefix)];
    if let Some(name) = &set.name {
        lines.push(format!("  name: {}", without_unsafe_chars(name)));
    }
    if let Some(description) = set.description.as_deref().filter(|text| !text.is_empty()) {
        lines.push(format!(
            "  description: {}",
            without_unsafe_chars(description)
        ));
    }
    lines.push(format!("  url: {}", without_unsafe_chars(&set.url)));
    lines.push(format!(
        "  ref: {}",
        set.git_ref
            .as_deref()
            .map(without_unsafe_chars)
            .unwrap_or_else(|| "the default branch".to_string())
    ));
    lines.push(format!(
        "  commit: {}",
        set.commit
            .as_deref()
            .map(short_commit)
            .unwrap_or_else(|| "-".to_string())
    ));
    lines.push(match set.updated_at {
        Some(at) => format!("  last update: {} ago", age(now, at)),
        None => "  last update: never updated".to_string(),
    });
    if let Some(at) = set.next_attempt_at {
        let when = if at <= now {
            "now".to_string()
        } else {
            format!("in {}", age(at, now))
        };
        lines.push(format!("  next attempt: {when}"));
    }
    if set.updating {
        lines.push("  state: updating".to_string());
    } else if set.requested {
        lines.push("  state: update requested".to_string());
    }
    for problem in &set.problems {
        lines.push(format!("  problem: {}", without_unsafe_chars(problem)));
    }
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

/// The problems of `catalog-sets.yaml`, if any.
fn registration_problems(listing: &CatalogSetListResponse) -> String {
    if listing.problems.is_empty() {
        return String::new();
    }
    let mut out = String::from("\nProblems of catalog-sets.yaml:\n");
    for problem in &listing.problems {
        out.push_str(&format!("  {}\n", without_unsafe_chars(problem)));
    }
    out
}

/// The first characters of a commit id.
fn short_commit(commit: &str) -> String {
    without_unsafe_chars(commit)
        .chars()
        .take(SHORT_COMMIT)
        .collect()
}
