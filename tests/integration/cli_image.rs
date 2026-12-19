//! `narsor-cli image check | build | publish | skip` (KTD14) through the
//! shared task image flow, with doubles of the owner API, the one-shot
//! controller (it writes the real state file) and the Docker daemon.

use std::path::PathBuf;
use std::sync::Arc;

use clap::Parser;
use narsor::api::ClientError;
use narsor::cli::commands::operate;
use narsor::cli::{Cli, ImageCommand};
use narsor_api_client::task_image::testing::{task, FakeController, FakeDocker, FakeServer};
use narsor_api_client::task_image::{TaskImageFlow, TaskImageSettings};
use narsor_protocol::controller::{ImageCapability, ImageUser};
use narsor_shared::task_image_state::Finding;

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("narsor-cli-image-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Fixture {
    _dir: TempDir,
    server: Arc<FakeServer>,
    controller: Arc<FakeController>,
    flow: TaskImageFlow,
}

/// A local Docker controller on this computer's daemon.
fn fixture(target: ImageCapability) -> Fixture {
    let dir = TempDir::new();
    let server = Arc::new(FakeServer::with_target(Some(target)));
    let controller = Arc::new(FakeController::new(&dir.0));
    let flow = TaskImageFlow::new(
        server.clone(),
        controller.clone(),
        Arc::new(FakeDocker(Some("daemon-a".into()))),
        &dir.0,
        TaskImageSettings {
            check_interval: Some(86_400),
            registry: None,
            runtime: None,
        },
    );
    Fixture {
        _dir: dir,
        server,
        controller,
        flow,
    }
}

fn local_docker() -> ImageCapability {
    ImageCapability::Docker {
        daemon_id: "daemon-a".into(),
        user: ImageUser {
            uid: 1000,
            gid: 1000,
        },
    }
}

fn check() -> ImageCommand {
    ImageCommand::Check {
        force: false,
        runtime: None,
    }
}

fn build() -> ImageCommand {
    ImageCommand::Build {
        push: None,
        runtime: None,
    }
}

#[tokio::test]
async fn image_check_exits_3_while_a_change_is_proposed_and_0_without_one() {
    let glab = Finding::ComponentChanged {
        component: "glab".into(),
        from: Some("1.52.0".into()),
        to: "1.53.0".into(),
    };
    let unknown = Finding::ComponentUnknown {
        component: "claude".into(),
        warning: "the script failed".into(),
    };
    for (findings, exit_code) in [(vec![glab, unknown.clone()], 3), (vec![unknown], 0)] {
        let fx = fixture(local_docker());
        *fx.controller.findings.lock().unwrap() = findings;

        let outcome = operate(&fx.flow, check()).await.expect("checked");

        assert_eq!(outcome.exit_code, exit_code, "{}", outcome.output);
        assert_eq!(
            outcome.output.contains("glab 1.52.0 → 1.53.0"),
            exit_code == 3,
            "{}",
            outcome.output
        );
    }
}

#[tokio::test]
async fn image_check_with_the_target_none_says_so_and_exits_0() {
    let fx = fixture(ImageCapability::None);

    let outcome = operate(&fx.flow, check()).await.expect("answered");

    assert_eq!(outcome.exit_code, 0);
    assert_eq!(outcome.output, "The controller runs no task image.\n");
}

/// AE1 and AE10: the build is published, and only the stopped tasks on the
/// older image are offered a refresh.
#[tokio::test]
async fn image_build_publishes_and_lists_the_stopped_tasks_on_an_older_image() {
    let fx = fixture(local_docker());
    let old = "sha256:old";
    *fx.server.tasks.lock().unwrap() = vec![
        task("stopped-1", Some(old), true),
        task("stopped-2", Some(old), true),
        task("running", Some(old), false),
    ];

    let outcome = operate(&fx.flow, build()).await.expect("built");

    assert_eq!(outcome.exit_code, 0, "{outcome:?}");
    let published = fx.server.record().expect("the next GET returns the record");
    assert_eq!(published.generation, 1);
    let refreshes: Vec<&str> = outcome
        .output
        .lines()
        .filter(|line| line.contains("task refresh-env"))
        .collect();
    assert_eq!(
        refreshes,
        [
            "  narsor-cli task refresh-env stopped-1",
            "  narsor-cli task refresh-env stopped-2"
        ]
    );
}

#[tokio::test]
async fn a_build_that_was_not_published_waits_for_image_publish() {
    let fx = fixture(local_docker());
    *fx.server.publish_failure.lock().unwrap() =
        Some(ClientError::Unavailable("connection refused".into()));

    let failed = operate(&fx.flow, build()).await.expect("built");

    assert_eq!(failed.exit_code, 1);
    assert!(failed.error.unwrap().contains("narsor-cli image publish"));
    assert_eq!(fx.server.record(), None);
    let waiting = operate(&fx.flow, check()).await.expect("checked");
    assert_eq!(waiting.exit_code, 3, "{}", waiting.output);

    let published = operate(&fx.flow, ImageCommand::Publish)
        .await
        .expect("published");

    assert_eq!(published.exit_code, 0, "{published:?}");
    assert!(fx.server.record().is_some());
}

#[test]
fn image_refresh_is_gone() {
    let error = Cli::try_parse_from(["narsor-cli", "image", "refresh"]).expect_err("removed");

    assert_eq!(error.exit_code(), 2);
}
