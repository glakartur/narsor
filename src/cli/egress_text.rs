//! What `narsor-cli egress …` prints: pure functions of the server's
//! answers, so the text is tested without a server.
//!
//! Everything the server sends (hosts, set prefixes, task ids) is cleaned
//! of what a terminal would act on before it is printed.

use chrono::{DateTime, Utc};
use narsor_model::domain::task_egress::EgressEntry;

use super::task_text::age;
use crate::controller_protocol::{
    EgressAppliesTo, EgressAttemptKind, EgressAttemptsView, EgressEntryForm, TaskEgressView,
};
use crate::domain::without_unsafe_chars;

/// What every egress command says on an instance whose controller runs
/// tasks locally (processes or Docker).
pub const LOCAL_NOTICE: &str = "The egress filter applies only to tasks on Kubernetes.";

/// Why `egress off` fails while the platform administrator requires the
/// filter.
pub const REQUIRED_REFUSAL: &str =
    "The platform administrator requires the egress filter for this instance.";

/// `host:ports` or `cidr:ports` with the ports that the entry allows (a
/// host without ports allows 443), cleaned. A form that is not an entry is
/// printed as sent.
pub fn entry_text(form: &EgressEntryForm) -> String {
    let text = match EgressEntry::try_from(form.clone()) {
        Ok(entry) => {
            let target = match &entry {
                EgressEntry::Host { host, .. } => host.clone(),
                EgressEntry::Cidr { cidr, .. } => cidr.clone(),
            };
            let ports: Vec<String> = entry.effective_ports().iter().map(u16::to_string).collect();
            if ports.is_empty() {
                target
            } else {
                format!("{target}:{}", ports.join(","))
            }
        }
        Err(_) => form
            .host
            .as_deref()
            .or(form.cidr.as_deref())
            .unwrap_or("?")
            .to_string(),
    };
    without_unsafe_chars(&text)
}

/// The notice line for a local controller, empty otherwise.
pub fn local_notice(applies_to: EgressAppliesTo) -> String {
    match applies_to {
        EgressAppliesTo::Local => format!("{LOCAL_NOTICE}\n"),
        EgressAppliesTo::Kubernetes | EgressAppliesTo::Unknown => String::new(),
    }
}

/// `egress status`, and what a change prints: whether the filter is on,
/// whether it is required, the own entries and the entries of the sets.
pub fn status_output(view: &TaskEgressView) -> String {
    let mut out = local_notice(view.applies_to);
    let on_off = |on: bool| if on { "on" } else { "off" };
    out.push_str(&format!("Filter:    {}\n", on_off(view.effective_enabled)));
    out.push_str(&format!(
        "Required:  {}\n",
        if view.required {
            "yes (set by the platform administrator)"
        } else {
            "no"
        }
    ));
    if view.required && !view.enabled {
        out.push_str("Your choice is off; the filter stays on while it is required.\n");
    }
    if view.applies_to == EgressAppliesTo::Unknown {
        out.push_str("Applies to: not known yet (no controller has reported how it runs tasks)\n");
    }
    out.push_str("Own entries:\n");
    if view.own_entries.is_empty() {
        out.push_str("  (none)\n");
    }
    for entry in &view.own_entries {
        out.push_str(&format!("  {}\n", entry_text(entry)));
    }
    out.push_str("Set entries:\n");
    if view.set_entries.is_empty() {
        out.push_str("  (none)\n");
    }
    for entry in &view.set_entries {
        out.push_str(&format!(
            "  {}: {} (from set, read-only)\n",
            without_unsafe_chars(&entry.set),
            entry_text(&entry.entry)
        ));
    }
    out
}

/// The name of a filter check.
pub fn attempt_kind_name(kind: EgressAttemptKind) -> &'static str {
    match kind {
        EgressAttemptKind::Dns => "dns",
        EgressAttemptKind::Tls => "tls",
        EgressAttemptKind::Http => "http",
        EgressAttemptKind::Tcp => "tcp",
    }
}

/// `egress attempts`: one line per record, the latest first, with its
/// task, target, port, check, count and when the first and the last
/// attempt were. `task` is the task the listing is limited to.
pub fn attempts_output(
    view: &EgressAttemptsView,
    now: DateTime<Utc>,
    task: Option<&str>,
) -> String {
    if view.records.is_empty() {
        return match task {
            Some(task) => format!(
                "No blocked attempts for task {}.\n",
                without_unsafe_chars(task)
            ),
            None => "No blocked attempts.\n".to_string(),
        };
    }
    let mut out = format!(
        "{:<24} {:<40} {:<5} {:>7}  {:<10} {}\n",
        "TASK", "TARGET:PORT", "CHECK", "COUNT", "FIRST", "LAST"
    );
    for record in &view.records {
        out.push_str(&format!(
            "{:<24} {:<40} {:<5} {:>7}  {:<10} {}\n",
            without_unsafe_chars(record.task.as_str()),
            format!("{}:{}", without_unsafe_chars(&record.target), record.port),
            attempt_kind_name(record.kind),
            record.count,
            format!("{} ago", age(now, record.first_at)),
            format!("{} ago", age(now, record.last_at)),
        ));
    }
    out
}
