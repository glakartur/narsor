//! The words `narsor-cli`, the TUI and `narsor-web` use for the task image.
//! Component names, versions, digests and warnings come from scripts,
//! registries and the state file: every one is made safe
//! ([`without_unsafe_chars`]) here, so a frontend only lays the lines out.
//! Each frontend passes its own way to run "Check now" (`check_now_hint`).

use narsor_protocol::controller::{PublishedTaskImage, TaskImageSecret};
use narsor_protocol::display::without_unsafe_chars;
use narsor_shared::task_image_state::{Finding, TaskImageState};

use super::PublicationTarget;

/// Why a build was dropped at publication (KTD10); each frontend adds its
/// next step.
pub const STALE_BUILD: &str = "Another task image was published after this build was based on \
     the previous one, so the build was dropped.";

/// A `sha256:` digest cut to its first 12 hex digits.
pub fn short_digest(digest: &str) -> String {
    let digest = without_unsafe_chars(digest);
    match digest.strip_prefix("sha256:") {
        Some(hex) if hex.len() > 12 && hex.is_char_boundary(12) => {
            format!("sha256:{}…", &hex[..12])
        }
        _ => digest,
    }
}

/// One line of the "Changes" list; `None` for a warning-only finding.
pub fn change_line(finding: &Finding) -> Option<String> {
    let text = without_unsafe_chars;
    Some(match finding {
        Finding::ComponentChanged {
            component,
            from: Some(from),
            to,
        } => format!("{} {} → {}", text(component), text(from), text(to)),
        Finding::ComponentChanged {
            component,
            from: None,
            to,
        } => format!("{} → {} (no published version)", text(component), text(to)),
        Finding::ScriptChanged { component } => {
            format!("{}: its scripts changed", text(component))
        }
        Finding::BaseNewDigest {
            reference,
            from,
            to,
        }
        | Finding::PublishNewVersion {
            reference,
            from,
            to,
        } => format!(
            "base {} {} → {}",
            text(reference),
            from.as_deref().map_or("?".to_string(), short_digest),
            short_digest(to)
        ),
        Finding::SecretsChanged {
            component,
            added,
            removed,
        } => {
            let list = |verb: &str, secrets: &[TaskImageSecret]| {
                let names: Vec<String> = secrets.iter().map(|s| text(&s.to_string())).collect();
                (!names.is_empty()).then(|| format!("{verb} {}", names.join(", ")))
            };
            let changes: Vec<String> = [list("new", added), list("removed", removed)]
                .into_iter()
                .flatten()
                .collect();
            format!(
                "{}: secrets changed: {}",
                text(component),
                changes.join("; ")
            )
        }
        Finding::DefinitionChanged => "the task image definition changed".to_string(),
        Finding::NotPublished => "no task image is published yet".to_string(),
        Finding::ComponentUnknown { .. }
        | Finding::ScriptNotAccepted { .. }
        | Finding::BaseSkipped
        | Finding::Unrecognized => return None,
    })
}

/// One line of the "Warnings" list; `None` for a finding that is not a
/// warning. `check_now_hint` says how to run and accept a changed script.
pub fn warning_line(finding: &Finding, check_now_hint: &str) -> Option<String> {
    match finding {
        Finding::ComponentUnknown { component, warning } => Some(format!(
            "{}: version unknown ({})",
            without_unsafe_chars(component),
            without_unsafe_chars(warning)
        )),
        Finding::ScriptNotAccepted { component, .. } => Some(format!(
            "{}: its version script changed in a catalog set and was not run. {check_now_hint}",
            without_unsafe_chars(component)
        )),
        _ => None,
    }
}

/// The changes and the warnings of the last check: its visible findings,
/// then the warnings of the check itself.
pub fn finding_lines(state: &TaskImageState, check_now_hint: &str) -> (Vec<String>, Vec<String>) {
    let visible = state.visible_findings();
    let changes = visible.iter().filter_map(|f| change_line(f)).collect();
    let warnings = visible
        .iter()
        .filter_map(|f| warning_line(f, check_now_hint))
        .chain(
            state
                .last_check
                .iter()
                .flat_map(|check| &check.warnings)
                .map(|warning| without_unsafe_chars(warning)),
        )
        .collect();
    (changes, warnings)
}

/// The published record in one line.
pub fn record_line(record: Option<&PublishedTaskImage>) -> String {
    match record {
        None => "No task image is published yet.".to_string(),
        Some(published) => format!(
            "Published task image: {} (generation {}, {})",
            published
                .record
                .image
                .as_str()
                .map(without_unsafe_chars)
                .unwrap_or_else(|| "of a kind this client does not know".to_string()),
            published.generation,
            published.published_at.format("%Y-%m-%d %H:%M UTC"),
        ),
    }
}

/// Where a new build goes, in words.
pub fn target_text(target: &PublicationTarget) -> String {
    match target {
        PublicationTarget::None => "none: the controller runs no task image".to_string(),
        PublicationTarget::Unknown => {
            "unknown: the controller of the instance has not reported yet".to_string()
        }
        PublicationTarget::Local { user } => {
            format!("this computer's Docker (task user {user})")
        }
        PublicationTarget::Registry { user } => {
            format!("a registry the controller pulls from (task user {user})")
        }
        PublicationTarget::DockerNotAnswering => {
            "none for now: Docker on the controller does not answer".to_string()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_drop_unsafe_characters_and_shorten_digests() {
        let digest = format!("sha256:{}", "a".repeat(64));
        let finding = Finding::BaseNewDigest {
            reference: "debian:trixie\u{1b}[2J".into(),
            from: None,
            to: digest,
        };

        assert_eq!(
            change_line(&finding).unwrap(),
            "base debian:trixie[2J ? → sha256:aaaaaaaaaaaa…"
        );
    }

    #[test]
    fn a_change_of_secrets_names_each_secret_and_where_it_goes() {
        let secret = |name: &str, env: Option<&str>, file: Option<&str>| TaskImageSecret {
            name: name.into(),
            env: env.map(str::to_string),
            file: file.map(str::to_string),
        };
        let finding = Finding::SecretsChanged {
            component: "team/glab".into(),
            added: vec![secret("gitlab-token", Some("GITLAB_TOKEN"), None)],
            removed: vec![secret("netrc", None, Some(".netrc"))],
        };

        assert_eq!(
            change_line(&finding).unwrap(),
            "team/glab: secrets changed: new gitlab-token (env GITLAB_TOKEN); \
             removed netrc (file ~/.netrc)"
        );
    }
}
