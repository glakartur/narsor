//! `narsor-cli image check | build | publish | skip` (KTD14): thin commands
//! over the shared flow of [`narsor_api_client::task_image`], which starts
//! the one-shot `narsor-controller local image …` and publishes the result.
//! What they print comes from the pure functions below. Each is for one
//! runtime (`--runtime`); only `check` without it is for both.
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

use narsor_api_client::task_image::text::{
    blocker_line, finding_lines, record_line, short_digest, target_text, users_line, STALE_BUILD,
};
use narsor_api_client::task_image::{
    self, CheckOutcome, CheckReport, ControllerProcess, LocalDocker, PublicationTarget,
    PublishOutcome, TaskImageError, TaskImageErrorKind, TaskImageFlow, TaskImageOverview,
    TaskImageSettings,
};
use narsor_protocol::controller::{PublishedTaskImage, RuntimeKind, TaskSummary};
use narsor_protocol::display::without_unsafe_chars;
use narsor_shared::task_image_state::{TaskImageState, TaskImageStateStore};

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

/// `narsor-cli image …`.
pub async fn image(
    command: ImageCommand,
    target: &ServerTarget,
    state: &Path,
    flags: &Flags,
    config: &Resolved,
) -> Result<()> {
    let outcome = if let ImageCommand::Skip { runtime } = command {
        // Local only: no server to connect to.
        skip(&TaskImageStateStore::new(state, runtime), runtime).await?
    } else {
        let client = crate::api::connect(target, state, flags)
            .await
            .map(crate::cli::remote::with_wake_notice)
            .map_err(CliError::failure)?;
        let controller = ControllerProcess::sibling()
            .map_err(cli_error)?
            .inherit_stderr();
        let flow = TaskImageFlow::new(
            RuntimeKind::Runner,
            Arc::new(client),
            Arc::new(controller),
            Arc::new(LocalDocker),
            state,
            TaskImageSettings::from_config(config),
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
        TaskImageErrorKind::Failure | TaskImageErrorKind::OldRuntime => {
            CliError::failure(error.message)
        }
    }
}

/// Runs one image command and returns what it prints. The runtime of the
/// command decides, not the one of `flow`.
pub async fn operate(flow: &TaskImageFlow, command: ImageCommand) -> Result<ImageOutcome> {
    match command {
        ImageCommand::Check {
            force,
            runtime: Some(runtime),
            definition,
        } => check(&for_runtime(flow, runtime, definition), force).await,
        ImageCommand::Check { force, .. } => check_all(flow, force).await,
        ImageCommand::Build {
            runtime,
            push,
            definition,
        } => {
            let flow = for_runtime(flow, runtime, definition);
            let built = flow.build(push).await.map_err(cli_error)?;
            let mut output = format!(
                "Built {}: {}\n",
                runtime.definition_name(),
                without_unsafe_chars(&built.report.image)
            );
            Ok(match built.publication {
                Ok(outcome) => {
                    let published = publication(runtime, outcome);
                    output.push_str(&published.output);
                    ImageOutcome {
                        output,
                        ..published
                    }
                }
                Err(error) => {
                    let mut said = format!("The image is built, but it was not published: {error}");
                    if flow.waits_for_publication().await {
                        let _ = write!(
                            said,
                            "\nIt waits for publication: run `narsor-cli image publish --runtime \
                             {runtime}`."
                        );
                    }
                    ImageOutcome::failed(output, said)
                }
            })
        }
        ImageCommand::Publish { runtime } => {
            let flow = flow.for_runtime(runtime);
            match flow.publish_pending().await {
                Ok(outcome) => Ok(publication(runtime, outcome)),
                Err(error) => {
                    let mut said = error.to_string();
                    if flow.waits_for_publication().await {
                        let _ = write!(
                            said,
                            "\nThe build still waits: run `narsor-cli image publish --runtime \
                             {runtime}` again."
                        );
                    }
                    Ok(ImageOutcome::failed(String::new(), said))
                }
            }
        }
        ImageCommand::Skip { runtime } => skip(flow.for_runtime(runtime).store(), runtime).await,
    }
}

/// `image check` of the runtime of `flow`.
async fn check(flow: &TaskImageFlow, force: bool) -> Result<ImageOutcome> {
    let checked = flow.check(force).await.map_err(cli_error)?;
    Ok(checked_outcome(flow.runtime(), &checked))
}

fn checked_outcome(runtime: RuntimeKind, checked: &CheckOutcome) -> ImageOutcome {
    ImageOutcome {
        output: check_output(runtime, &checked.overview, checked.report.as_ref()),
        exit_code: if checked.overview.needs_attention() {
            EXIT_PROPOSAL
        } else {
            EXIT_SUCCESS
        },
        error: None,
    }
}

/// `image check` of every runtime. A failure of one does not hide the
/// result of the other, and its exit code wins over a proposal. An old
/// `runtime.yaml` stops both for one reason, which is said once.
async fn check_all(flow: &TaskImageFlow, force: bool) -> Result<ImageOutcome> {
    let mut all = ImageOutcome::done(String::new());
    for runtime in RuntimeKind::ALL {
        match flow.for_runtime(runtime).check(force).await {
            Ok(checked) => {
                let one = checked_outcome(runtime, &checked);
                if !all.output.is_empty() {
                    all.output.push('\n');
                }
                all.output.push_str(&one.output);
                if all.error.is_none() {
                    all.exit_code = all.exit_code.max(one.exit_code);
                }
            }
            Err(error) => {
                let stops_all = error.kind == TaskImageErrorKind::OldRuntime;
                let error = cli_error(error);
                let message = match all.error.take() {
                    Some(first) => format!("{first}\n{}", error.message),
                    None => {
                        all.exit_code = error.exit_code;
                        error.message
                    }
                };
                all.error = Some(message);
                if stops_all {
                    break;
                }
            }
        }
    }
    Ok(all)
}

/// `image skip`: needs no server.
async fn skip(store: &TaskImageStateStore, runtime: RuntimeKind) -> Result<ImageOutcome> {
    let skipped = task_image::skip(store, runtime).await.map_err(cli_error)?;
    Ok(ImageOutcome::done(skip_output(runtime, &skipped)))
}

fn for_runtime(
    flow: &TaskImageFlow,
    runtime: RuntimeKind,
    definition: Option<std::path::PathBuf>,
) -> TaskImageFlow {
    let flow = flow.for_runtime(runtime);
    match definition {
        Some(file) => flow.with_definition(file),
        None => flow,
    }
}

/// What a publication for `runtime` prints, with the outdated stopped tasks.
fn publication(runtime: RuntimeKind, outcome: PublishOutcome) -> ImageOutcome {
    match outcome {
        PublishOutcome::NothingWaiting => ImageOutcome::done(format!(
            "No build of {} waits for publication.\n",
            runtime.definition_name()
        )),
        PublishOutcome::Stale => ImageOutcome::failed(
            String::new(),
            format!(
                "{}: {STALE_BUILD} Run `narsor-cli image check --runtime {runtime}` to compare \
                 with the new one.",
                runtime.definition_name()
            ),
        ),
        PublishOutcome::Published {
            record,
            stale_tasks,
        } => {
            let stale = stale_tasks.unwrap_or_else(|error| {
                eprintln!("narsor-cli: warning: {error}");
                Vec::new()
            });
            ImageOutcome::done(published_output(runtime, &record, &stale))
        }
    }
}

/// What `image check` prints about the `overview` of `runtime`.
pub fn check_output(
    runtime: RuntimeKind,
    overview: &TaskImageOverview,
    report: Option<&CheckReport>,
) -> String {
    let name = runtime.definition_name();
    if overview.target == PublicationTarget::None {
        return format!("{name}: the controller runs no image.\n");
    }
    if !overview.is_defined() {
        return format!("{name} is not defined: there is no definition file and no image.\n");
    }
    let mut out = String::new();
    let _ = writeln!(out, "{}", record_line(runtime, overview.record.as_ref()));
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

    let (changes, warnings) = finding_lines(state, &check_now(runtime));
    for (heading, lines) in [("Changes of", changes), ("Warnings for", warnings)] {
        if !lines.is_empty() {
            let _ = writeln!(out, "{heading} {name}:");
            for line in &lines {
                let _ = writeln!(out, "  {line}");
            }
        }
    }
    if state.docker_unavailable() {
        out.push_str("Docker is not available: the base image was not checked.\n");
    }
    let _ = writeln!(out, "{}", next_step(runtime, state));
    out
}

/// "Check now" of the command line.
fn check_now(runtime: RuntimeKind) -> String {
    format!("run `narsor-cli image check --runtime {runtime} --force`")
}

fn next_step(runtime: RuntimeKind, state: &TaskImageState) -> String {
    let name = runtime.definition_name();
    if state.pending_publication.is_some() {
        format!(
            "A build of {name} waits for publication. Next: narsor-cli image publish --runtime \
             {runtime}"
        )
    } else if !state.needs_proposal() {
        format!("Nothing to do for {name}.")
    } else if let Some(blocker) = state.build_blocker() {
        blocker_line(blocker, &check_now(runtime))
    } else {
        format!(
            "Next: narsor-cli image build --runtime {runtime} (or narsor-cli image skip --runtime \
             {runtime} to hide these versions)"
        )
    }
}

/// What a publication prints: the published image, then the outdated stopped
/// tasks, each with its refresh command (R16).
pub fn published_output(
    runtime: RuntimeKind,
    published: &PublishedTaskImage,
    stale: &[TaskSummary],
) -> String {
    let mut out = format!(
        "Published {}: {} (generation {}). {}\n",
        runtime.definition_name(),
        published
            .record
            .image
            .as_str()
            .map(without_unsafe_chars)
            .unwrap_or_default(),
        published.generation,
        users_line(runtime)
    );
    if !stale.is_empty() {
        out.push_str(
            "These stopped tasks still use the older runtime. Refresh the environment of each to \
             use the new one:\n",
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
pub fn skip_output(runtime: RuntimeKind, state: &TaskImageState) -> String {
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
    let name = runtime.definition_name();
    if lines.is_empty() {
        return format!("Nothing to skip for {name}.\n");
    }
    let mut out =
        format!("Skipped for {name}; these values are not proposed again, any other value is:\n");
    for line in lines {
        let _ = writeln!(out, "  {line}");
    }
    out
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};
    use narsor_api_client::task_image::testing::{component_changed, record, registry_image, task};
    use narsor_protocol::controller::{ImageUser, TaskImageSecret};
    use narsor_shared::task_image_state::{Finding, LastCheck};

    use super::*;

    fn overview(findings: Vec<Finding>) -> TaskImageOverview {
        TaskImageOverview {
            record: None,
            target: PublicationTarget::Local {
                user: ImageUser {
                    uid: 1000,
                    gid: 1000,
                },
                engine: crate::config::local_controller::ContainerEngine::Docker,
            },
            state: TaskImageState {
                last_check: Some(LastCheck {
                    checked_at: Utc.with_ymd_and_hms(2026, 12, 19, 9, 0, 0).unwrap(),
                    baseline_generation: Some(1),
                    findings,
                    warnings: Vec::new(),
                    needs_no_image_build: false,
                }),
                ..TaskImageState::default()
            },
        }
    }

    #[test]
    fn a_check_shows_the_version_change_the_unknown_version_and_the_next_step() {
        let text = check_output(
            RuntimeKind::Runner,
            &overview(vec![
                component_changed("glab", "1.52.0", "1.53.0"),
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
            text.contains("Warnings for runtime-runner:\n  claude: version unknown"),
            "{text}"
        );
        assert!(
            text.contains("Next: narsor-cli image build --runtime runner"),
            "{text}"
        );
    }

    /// The next step is one that works: a build that would be refused is not
    /// proposed, one that needs no Docker is.
    #[test]
    fn the_next_step_of_a_change_is_a_build_only_when_it_can_run() {
        let new_secrets = Finding::SetSecretsNotAccepted {
            component: "team/glab".into(),
            secrets: vec![TaskImageSecret {
                name: "gitlab-token".into(),
                env: Some("TEAM_TOKEN".into()),
                file: None,
            }],
        };
        for (finding, needs_no_image_build, builds, said) in [
            (Finding::BaseSkipped, false, false, "Start Docker"),
            (Finding::BaseSkipped, true, true, "Docker is not available"),
            (
                new_secrets,
                true,
                false,
                "team/glab: the catalog set asks for gitlab-token (env TEAM_TOKEN). To accept \
                 this, run `narsor-cli image check --runtime automation --force`",
            ),
        ] {
            let mut overview =
                overview(vec![component_changed("glab", "1.52.0", "1.53.0"), finding]);
            let check = overview.state.last_check.as_mut().unwrap();
            check.needs_no_image_build = needs_no_image_build;

            let text = check_output(RuntimeKind::Automation, &overview, None);

            assert!(text.contains(said), "{text}");
            assert_eq!(
                text.contains("image build --runtime automation"),
                builds,
                "{text}"
            );
        }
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

        let text = published_output(RuntimeKind::Runner, &published, &stale);

        assert!(text.starts_with(&format!(
            "Published runtime-runner: registry.example/team/narsor-task-image@sha256:{} (generation 4)",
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
