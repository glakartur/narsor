//! `narsor-cli image check | build | publish | skip` (KTD14): thin commands
//! over the shared flow of [`narsor_api_client::task_image`], which starts
//! the one-shot `narsor-controller local image …` and publishes the result.
//! What they print comes from the pure functions below.
//!
//! | command | exit code |
//! | --- | --- |
//! | `check` | 0 nothing to do, 3 a build or a publication waits, 1 failure |
//! | `build` | 0 built and published, 1 failure (a build that was not published waits) |
//! | `publish` | 0 published or nothing waits, 1 failure |
//! | `skip` | 0 |

use std::fmt::Write as _;
use std::path::Path;
use std::sync::Arc;

use narsor_api_client::task_image::{
    self, published_reference, CheckReport, ControllerProcess, LocalDocker, PublicationTarget,
    PublishOutcome, TaskImageError, TaskImageErrorKind, TaskImageFlow, TaskImageOverview,
    TaskImageSettings,
};
use narsor_protocol::controller::{PublishedTaskImage, TaskSummary};
use narsor_protocol::display::without_unsafe_chars;
use narsor_shared::task_image_state::{Finding, TaskImageState, TaskImageStateStore};

use super::{CliError, Result};
use crate::api::ServerTarget;
use crate::cli::{ImageCommand, EXIT_FAILURE, EXIT_PROPOSAL, EXIT_SUCCESS};
use crate::config::{Flags, Resolved};

/// What a command prints on stdout, its exit code, and the message for
/// stderr when it did not succeed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageOutcome {
    pub output: String,
    pub exit_code: i32,
    pub error: Option<String>,
}

impl ImageOutcome {
    fn done(output: String) -> Self {
        Self {
            output,
            exit_code: EXIT_SUCCESS,
            error: None,
        }
    }

    fn failed(output: String, error: String) -> Self {
        Self {
            output,
            exit_code: EXIT_FAILURE,
            error: Some(error),
        }
    }
}

/// The flow's settings from the CLI's configuration.
pub fn image_settings(config: &Resolved) -> TaskImageSettings {
    TaskImageSettings {
        check_interval: config.image_check_interval(),
        registry: config.image_registry().map(str::to_string),
        runtime: None,
    }
}

/// `narsor-cli image …`.
pub async fn image(
    command: ImageCommand,
    target: &ServerTarget,
    state: &Path,
    flags: &Flags,
    config: &Resolved,
) -> Result<()> {
    let outcome = if matches!(command, ImageCommand::Skip) {
        // Local only: no server to connect to.
        let skipped = task_image::skip(&TaskImageStateStore::new(state))
            .await
            .map_err(cli_error)?;
        ImageOutcome::done(skip_output(&skipped))
    } else {
        let client = crate::api::connect(target, state, flags)
            .await
            .map(crate::cli::remote::with_wake_notice)
            .map_err(CliError::failure)?;
        let controller = ControllerProcess::sibling()
            .map_err(cli_error)?
            .inherit_stderr();
        let flow = TaskImageFlow::new(
            Arc::new(client),
            Arc::new(controller),
            Arc::new(LocalDocker),
            state,
            image_settings(config),
        );
        operate(&flow, command).await?
    };
    print!("{}", outcome.output);
    match outcome.exit_code {
        EXIT_SUCCESS => Ok(()),
        exit_code => Err(CliError {
            message: outcome.error.unwrap_or_default(),
            exit_code,
        }),
    }
}

fn cli_error(error: TaskImageError) -> CliError {
    match error.kind {
        TaskImageErrorKind::Usage => CliError::usage(error.message),
        TaskImageErrorKind::Failure => CliError::failure(error.message),
    }
}

/// Runs one image command on `flow` and returns what it prints.
pub async fn operate(flow: &TaskImageFlow, command: ImageCommand) -> Result<ImageOutcome> {
    match command {
        ImageCommand::Check { force, runtime } => {
            let flow = with_runtime(flow, runtime);
            let checked = flow.check(force).await.map_err(cli_error)?;
            let output = check_output(&checked.overview, checked.report.as_ref());
            Ok(ImageOutcome {
                output,
                exit_code: if checked.overview.needs_attention() {
                    EXIT_PROPOSAL
                } else {
                    EXIT_SUCCESS
                },
                error: None,
            })
        }
        ImageCommand::Build { push, runtime } => {
            let flow = with_runtime(flow, runtime);
            let built = flow.build(push).await.map_err(cli_error)?;
            let mut output = format!("Built {}\n", without_unsafe_chars(&built.report.image));
            Ok(match built.publication {
                Ok(outcome) => {
                    let published = publication(&flow, outcome).await;
                    output.push_str(&published.output);
                    ImageOutcome {
                        output,
                        ..published
                    }
                }
                Err(error) => ImageOutcome::failed(
                    output,
                    format!(
                        "The image is built, but it was not published: {error}\nIt waits for \
                         publication: run `narsor-cli image publish`."
                    ),
                ),
            })
        }
        ImageCommand::Publish => match flow.publish_pending().await {
            Ok(outcome) => Ok(publication(flow, outcome).await),
            Err(error) => Ok(ImageOutcome::failed(
                String::new(),
                format!("{error}\nThe build still waits: run `narsor-cli image publish` again."),
            )),
        },
        ImageCommand::Skip => {
            let skipped = flow.skip().await.map_err(cli_error)?;
            Ok(ImageOutcome::done(skip_output(&skipped)))
        }
    }
}

fn with_runtime(flow: &TaskImageFlow, runtime: Option<std::path::PathBuf>) -> TaskImageFlow {
    match runtime {
        Some(runtime) => flow.clone().with_runtime(runtime),
        None => flow.clone(),
    }
}

/// What a publication prints, with the stopped tasks on an older image.
async fn publication(flow: &TaskImageFlow, outcome: PublishOutcome) -> ImageOutcome {
    match outcome {
        PublishOutcome::NothingWaiting => {
            ImageOutcome::done("No build waits for publication.\n".to_string())
        }
        PublishOutcome::Stale => ImageOutcome::failed(String::new(), STALE.to_string()),
        PublishOutcome::Published(published) => {
            let mut output = String::new();
            let stale = match flow.stale_tasks(&published).await {
                Ok(stale) => stale,
                Err(error) => {
                    eprintln!("narsor-cli: warning: {error}");
                    Vec::new()
                }
            };
            output.push_str(&published_output(&published, &stale));
            ImageOutcome::done(output)
        }
    }
}

/// Why a stale build was dropped.
pub const STALE: &str = "Another task image was published after this build was based on the \
     previous one, so the build was dropped. Run `narsor-cli image check` to compare with the \
     new one.";

/// What `image check` prints about `overview`.
pub fn check_output(overview: &TaskImageOverview, report: Option<&CheckReport>) -> String {
    if overview.target == PublicationTarget::None {
        return "The controller runs no task image.\n".to_string();
    }
    let mut out = String::new();
    let _ = writeln!(out, "{}", record_line(overview.record.as_ref()));
    let _ = writeln!(out, "Target: {}", target_text(&overview.target));
    let state = &overview.state;
    match &state.last_check {
        Some(check) => {
            let fresh = report.is_some_and(|report| !report.checked);
            let _ = writeln!(
                out,
                "Last check: {}{}",
                check.checked_at.format("%Y-%m-%d %H:%M UTC"),
                if fresh {
                    " (not due again yet; --force checks now)"
                } else {
                    ""
                }
            );
        }
        None => out.push_str("No check has run yet.\n"),
    }

    let visible = state.visible_findings();
    let changes: Vec<String> = visible.iter().filter_map(|f| change_line(f)).collect();
    if !changes.is_empty() {
        out.push_str("Changes:\n");
        for line in &changes {
            let _ = writeln!(out, "  {line}");
        }
    }
    let mut warnings: Vec<String> = visible.iter().filter_map(|f| warning_line(f)).collect();
    warnings.extend(
        state
            .last_check
            .iter()
            .flat_map(|check| &check.warnings)
            .map(|warning| without_unsafe_chars(warning)),
    );
    if !warnings.is_empty() {
        out.push_str("Warnings:\n");
        for line in &warnings {
            let _ = writeln!(out, "  {line}");
        }
    }
    let docker_missing = state.docker_unavailable();
    if docker_missing {
        out.push_str(
            "Docker is not available: the base image was not checked and nothing can be built \
             on this computer.\n",
        );
    }
    let _ = writeln!(out, "{}", next_step(state, docker_missing));
    out
}

fn record_line(record: Option<&PublishedTaskImage>) -> String {
    match record {
        None => "No task image is published yet.".to_string(),
        Some(published) => format!(
            "Published task image: {} (generation {}, {})",
            published_reference(published)
                .map(without_unsafe_chars)
                .unwrap_or_else(|| "of a kind this client does not know".to_string()),
            published.generation,
            published.published_at.format("%Y-%m-%d %H:%M UTC"),
        ),
    }
}

fn target_text(target: &PublicationTarget) -> String {
    match target {
        PublicationTarget::None => "none".to_string(),
        PublicationTarget::Unknown => {
            "unknown: the controller of the instance has not reported yet".to_string()
        }
        PublicationTarget::Local { user } => {
            format!("this computer's Docker (task user {user})")
        }
        PublicationTarget::Registry { user } => {
            format!("a registry the controller pulls from (task user {user})")
        }
    }
}

pub fn short_digest(digest: &str) -> String {
    let digest = without_unsafe_chars(digest);
    match digest.strip_prefix("sha256:") {
        Some(hex) if hex.len() > 12 => format!("sha256:{}…", &hex[..12]),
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
        Finding::DefinitionChanged => "the task image definition changed".to_string(),
        Finding::NotPublished => "no task image is published yet".to_string(),
        Finding::ComponentUnknown { .. }
        | Finding::ScriptNotAccepted { .. }
        | Finding::BaseSkipped
        | Finding::Unrecognized => return None,
    })
}

/// One line of the "Warnings" list.
fn warning_line(finding: &Finding) -> Option<String> {
    match finding {
        Finding::ComponentUnknown { component, warning } => Some(format!(
            "{}: version unknown ({})",
            without_unsafe_chars(component),
            without_unsafe_chars(warning)
        )),
        Finding::ScriptNotAccepted { component, .. } => Some(format!(
            "{}: its version script changed in a catalog set and was not run; `narsor-cli image \
             check --force` runs and accepts it",
            without_unsafe_chars(component)
        )),
        _ => None,
    }
}

fn next_step(state: &TaskImageState, docker_missing: bool) -> String {
    if state.pending_publication.is_some() {
        "A build waits for publication. Next: narsor-cli image publish".to_string()
    } else if !state.needs_proposal() {
        "Nothing to do.".to_string()
    } else if docker_missing {
        "Next: start Docker, then run narsor-cli image check --force".to_string()
    } else {
        "Next: narsor-cli image build (or narsor-cli image skip to hide these versions)".to_string()
    }
}

/// What a publication prints: the published image, then the stopped tasks
/// that still run an older one, each with its refresh command (R16).
pub fn published_output(published: &PublishedTaskImage, stale: &[TaskSummary]) -> String {
    let mut out = format!(
        "Published {} (generation {}). New tasks use it.\n",
        published_reference(published)
            .map(without_unsafe_chars)
            .unwrap_or_default(),
        published.generation
    );
    if !stale.is_empty() {
        out.push_str(
            "These stopped tasks run an older image. Refresh the environment of each to use the \
             new one:\n",
        );
        for task in stale {
            let _ = write!(out, "  narsor-cli task refresh-env {}", task.task_id);
            if let Some(title) = &task.title {
                let _ = write!(out, "  # {}", without_unsafe_chars(title));
            }
            out.push('\n');
        }
    }
    out
}

/// What `image skip` prints.
pub fn skip_output(state: &TaskImageState) -> String {
    let mut lines: Vec<String> = state
        .skipped
        .components
        .iter()
        .map(|(component, version)| {
            format!(
                "{} {}",
                without_unsafe_chars(component),
                without_unsafe_chars(version)
            )
        })
        .collect();
    if let Some(base) = &state.skipped.base {
        lines.push(format!("base {}", short_digest(base)));
    }
    if lines.is_empty() {
        return "Nothing to skip.\n".to_string();
    }
    let mut out = "Skipped; these values are not proposed again, any other value is:\n".to_string();
    for line in lines {
        let _ = writeln!(out, "  {line}");
    }
    out
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};
    use narsor_api_client::task_image::testing::{record, registry_image, task};
    use narsor_protocol::controller::ImageUser;
    use narsor_shared::task_image_state::LastCheck;

    use super::*;

    fn overview(findings: Vec<Finding>) -> TaskImageOverview {
        TaskImageOverview {
            record: None,
            target: PublicationTarget::Local {
                user: ImageUser {
                    uid: 1000,
                    gid: 1000,
                },
            },
            state: TaskImageState {
                last_check: Some(LastCheck {
                    checked_at: Utc.with_ymd_and_hms(2026, 12, 19, 9, 0, 0).unwrap(),
                    baseline_generation: Some(1),
                    findings,
                    warnings: Vec::new(),
                }),
                ..TaskImageState::default()
            },
        }
    }

    #[test]
    fn a_check_shows_the_version_change_the_unknown_version_and_the_next_step() {
        let text = check_output(
            &overview(vec![
                Finding::ComponentChanged {
                    component: "glab".into(),
                    from: Some("1.52.0".into()),
                    to: "1.53.0".into(),
                },
                Finding::ComponentUnknown {
                    component: "claude".into(),
                    warning: "the script ran longer than 60 s".into(),
                },
            ]),
            Some(&CheckReport {
                checked: true,
                proposal: true,
            }),
        );

        assert!(text.contains("  glab 1.52.0 → 1.53.0\n"), "{text}");
        assert!(
            text.contains("Warnings:\n  claude: version unknown"),
            "{text}"
        );
        assert!(text.contains("Next: narsor-cli image build"), "{text}");
    }

    #[test]
    fn without_docker_the_check_says_so_instead_of_proposing_a_build() {
        let text = check_output(
            &overview(vec![
                Finding::ComponentChanged {
                    component: "glab".into(),
                    from: Some("1.52.0".into()),
                    to: "1.53.0".into(),
                },
                Finding::BaseSkipped,
            ]),
            None,
        );

        assert!(text.contains("Docker is not available"), "{text}");
        assert!(!text.contains("image build"), "{text}");
    }

    #[test]
    fn a_publication_lists_each_stale_task_with_its_refresh_command() {
        let published = PublishedTaskImage {
            generation: 4,
            published_at: Utc::now(),
            record: record(registry_image('a'), &[]),
        };
        let stale = [
            task("t-1", Some("old"), true),
            task("t-2", Some("old"), true),
        ];

        let text = published_output(&published, &stale);

        assert!(text.starts_with(&format!(
            "Published registry.example/team/narsor-task-image@sha256:{} (generation 4)",
            "a".repeat(64)
        )));
        assert!(
            text.contains("  narsor-cli task refresh-env t-1\n"),
            "{text}"
        );
        assert!(
            text.contains("  narsor-cli task refresh-env t-2\n"),
            "{text}"
        );
    }
}
