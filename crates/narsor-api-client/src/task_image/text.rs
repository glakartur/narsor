//! The words `narsor-cli`, the TUI and `narsor-web` use for the image of a
//! runtime.
//! Component names, versions, digests and warnings come from scripts,
//! registries and the state file: every one is made safe
//! ([`without_unsafe_chars`]) here, so a frontend only lays the lines out.
//! Each frontend passes its own way to run "Check now" (`check_now`), such as
//! `choose Check now`.

use narsor_protocol::controller::{PublishedTaskImage, RuntimeKind, TaskImageSecret};
use narsor_protocol::display::without_unsafe_chars;
use narsor_shared::config::local_controller::ContainerEngine;
use narsor_shared::task_image_state::{BuildBlocker, Finding, TaskImageState};

use super::PublicationTarget;

/// Why a build was dropped at publication (KTD10); each frontend adds its
/// next step.
pub const STALE_BUILD: &str = "Another image was published after this build was based on \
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
                (!secrets.is_empty()).then(|| format!("{verb} {}", secret_names(secrets)))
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
        Finding::DefinitionChanged => "the definition changed".to_string(),
        Finding::NotPublished => "no image is published yet".to_string(),
        Finding::ComponentUnknown { .. }
        | Finding::ScriptNotAccepted { .. }
        | Finding::SetSecretsNotAccepted { .. }
        | Finding::BaseSkipped
        | Finding::Unrecognized => return None,
    })
}

/// The secrets with their deliveries, in one safe line.
fn secret_names(secrets: &[TaskImageSecret]) -> String {
    let names: Vec<String> = secrets
        .iter()
        .map(|secret| without_unsafe_chars(&secret.to_string()))
        .collect();
    names.join(", ")
}

/// Why a proposed build is refused now, and the next step.
pub fn blocker_line(blocker: BuildBlocker, check_now: &str) -> String {
    match blocker {
        BuildBlocker::SetSecretsNotAccepted => format!(
            "A catalog set asks for secrets that you have not accepted yet. To see and accept \
             them, {check_now}; then build."
        ),
        BuildBlocker::DockerUnavailable => format!(
            "Docker is not available: nothing can be built on this computer. Start Docker, then \
             {check_now}."
        ),
    }
}

/// One line of the "Warnings" list; `None` for a finding that is not a
/// warning. `check_now` says how to accept a change of a catalog set.
pub fn warning_line(finding: &Finding, check_now: &str) -> Option<String> {
    match finding {
        Finding::ComponentUnknown { component, warning } => Some(format!(
            "{}: version unknown ({})",
            without_unsafe_chars(component),
            without_unsafe_chars(warning)
        )),
        Finding::ScriptNotAccepted { component, .. } => Some(format!(
            "{}: its version script changed in a catalog set and was not run. To run and accept \
             it, {check_now}.",
            without_unsafe_chars(component)
        )),
        Finding::SetSecretsNotAccepted { component, secrets } => Some(format!(
            "{}: the catalog set asks for {}. To accept this, {check_now}.",
            without_unsafe_chars(component),
            secret_names(secrets)
        )),
        _ => None,
    }
}

/// The changes and the warnings of the last check: its visible findings,
/// then the warnings of the check itself.
pub fn finding_lines(state: &TaskImageState, check_now: &str) -> (Vec<String>, Vec<String>) {
    let visible = state.visible_findings();
    let changes = visible.iter().filter_map(|f| change_line(f)).collect();
    let warnings = visible
        .iter()
        .filter_map(|f| warning_line(f, check_now))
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

/// The published record of `runtime` in one line.
pub fn record_line(runtime: RuntimeKind, record: Option<&PublishedTaskImage>) -> String {
    let runtime = runtime.definition_name();
    match record {
        None => format!("{runtime}: no image is published yet."),
        Some(published) => format!(
            "{runtime}: published {} (generation {}, {})",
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

/// The name of the image of `runtime` in the menus and headings of the TUI
/// and the web UI.
pub fn title(runtime: RuntimeKind) -> &'static str {
    match runtime {
        RuntimeKind::Runner => "Runner image",
        RuntimeKind::Automation => "Automation image",
    }
}

/// Who uses a new image of `runtime`, after its publication.
pub fn users_line(runtime: RuntimeKind) -> &'static str {
    match runtime {
        RuntimeKind::Runner => "New tasks use it.",
        RuntimeKind::Automation => "Automation scripts use it.",
    }
}

/// Where a new build goes, in words.
pub fn target_text(target: &PublicationTarget) -> String {
    match target {
        PublicationTarget::None => "none: the controller runs no image".to_string(),
        PublicationTarget::Unknown => {
            "unknown: the controller of the instance has not reported yet".to_string()
        }
        PublicationTarget::Local { user, engine } => {
            let engine = match engine {
                ContainerEngine::Docker => "Docker",
                ContainerEngine::Podman => "Podman",
            };
            format!("this computer's {engine} (task user {user})")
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
