//! `narsor-cli image check | build | publish | skip` (KTD14) through the
//! shared task image flow, with doubles of the owner API, the one-shot
//! controller (it writes the real state file) and the Docker daemon.

use std::os::unix::fs::PermissionsExt as _;
use std::sync::Arc;

use clap::Parser;
use narsor::api::ClientError;
use narsor::cli::commands::operate;
use narsor::cli::{Cli, ImageCommand};
use narsor_api_client::task_image::testing::{
    component_changed, docker, task, FakeDocker, FlowHarness,
};
use narsor_api_client::task_image::{ControllerProcess, TaskImageFlow, TaskImageSettings};
use narsor_protocol::controller::{
    ImageCapability, ImageUser, RuntimeKind, TASK_IMAGE_INVALID_CODE,
};
use narsor_shared::task_image_state::{Finding, EXIT_OLD_RUNTIME};

/// A controller of `target`, on this computer's Docker daemon `daemon-a`.
fn fixture(target: ImageCapability) -> FlowHarness {
    FlowHarness::new(Some(target), Some("daemon-a"), TaskImageSettings::default())
}

fn local_docker() -> ImageCapability {
    docker(
        "daemon-a",
        ImageUser {
            uid: 1000,
            gid: 1000,
        },
    )
}

fn check() -> ImageCommand {
    ImageCommand::Check {
        force: false,
        runtime: None,
        definition: None,
    }
}

fn build() -> ImageCommand {
    ImageCommand::Build {
        runtime: RuntimeKind::Runner,
        push: None,
        definition: None,
    }
}

#[tokio::test]
async fn image_check_exits_3_while_a_change_is_proposed_and_0_without_one() {
    let glab = component_changed("glab", "1.52.0", "1.53.0");
    let unknown = Finding::ComponentUnknown {
        component: "claude".into(),
        warning: "the script failed".into(),
    };
    for (findings, exit_code) in [(vec![glab, unknown.clone()], 3), (vec![unknown], 0)] {
        let fx = fixture(local_docker());
        fx.finds(findings);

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
    assert_eq!(
        outcome.output,
        "runtime-runner: the controller runs no image.\n\nruntime-automation: the controller runs \
         no image.\n"
    );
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
    assert!(failed
        .error
        .unwrap()
        .contains("narsor-cli image publish --runtime runner"));
    assert_eq!(fx.server.record(), None);
    let waiting = operate(&fx.flow, check()).await.expect("checked");
    assert_eq!(waiting.exit_code, 3, "{}", waiting.output);

    let published = operate(
        &fx.flow,
        ImageCommand::Publish {
            runtime: RuntimeKind::Runner,
        },
    )
    .await
    .expect("published");

    assert_eq!(published.exit_code, 0, "{published:?}");
    assert!(fx.server.record().is_some());
}

/// The server refuses the same record every time, so nothing tells the user
/// to send it again.
#[tokio::test]
async fn a_build_that_the_server_finds_not_valid_does_not_wait() {
    let fx = fixture(local_docker());
    let invalid = || ClientError::Request {
        code: TASK_IMAGE_INVALID_CODE.into(),
        message: "tools are not supported".into(),
    };
    let publish = ImageCommand::Publish {
        runtime: RuntimeKind::Runner,
    };
    *fx.server.publish_failure.lock().unwrap() =
        Some(ClientError::Unavailable("connection refused".into()));
    operate(&fx.flow, build()).await.expect("built");

    for command in [publish, build()] {
        *fx.server.publish_failure.lock().unwrap() = Some(invalid());

        let refused = operate(&fx.flow, command).await.expect("answered");

        assert_eq!(refused.exit_code, 1);
        let error = refused.error.unwrap();
        assert!(error.contains("tools are not supported"), "{error}");
        assert!(!error.contains("image publish"), "{error}");
    }
}

/// An old `runtime.yaml` stops both runtimes for one reason.
#[tokio::test]
async fn image_check_of_both_says_once_that_an_old_runtime_yaml_must_go() {
    let fx = fixture(local_docker());
    let program = fx.dir.path().join("narsor-controller");
    let script = format!("#!/bin/sh\necho 'move it by hand' >&2\nexit {EXIT_OLD_RUNTIME}\n");
    std::fs::write(&program, script).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
    let flow = TaskImageFlow::new(
        RuntimeKind::Runner,
        fx.server.clone(),
        Arc::new(ControllerProcess::new(program)),
        Arc::new(FakeDocker(Vec::new())),
        fx.dir.path(),
        TaskImageSettings::default(),
    );

    let outcome = operate(&flow, check()).await.expect("answered");

    assert_eq!(outcome.exit_code, 1);
    let error = outcome.error.unwrap();
    assert_eq!(error.matches("move it by hand").count(), 1, "{error}");
}

/// Without `--runtime` both are checked. An instance without automations
/// sees no proposal for them.
#[tokio::test]
async fn image_check_without_a_runtime_checks_both() {
    let change = || vec![component_changed("glab", "1.52.0", "1.53.0")];
    for (runner, automation, exit_code, said) in [
        (vec![], None, 0, "runtime-automation is not defined"),
        (
            vec![],
            Some(vec![]),
            0,
            "Nothing to do for runtime-automation",
        ),
        (
            vec![],
            Some(change()),
            3,
            "image build --runtime automation",
        ),
        (change(), None, 3, "image build --runtime runner"),
    ] {
        let fx = fixture(local_docker());
        fx.finds(runner);
        if let Some(findings) = automation {
            fx.finds_for(RuntimeKind::Automation, findings);
        }

        let outcome = operate(&fx.flow, check()).await.expect("checked");

        assert_eq!(outcome.exit_code, exit_code, "{said}: {}", outcome.output);
        assert!(outcome.output.contains(said), "{said}: {}", outcome.output);
    }
}

#[test]
fn a_command_that_changes_a_runtime_must_name_it() {
    let parse = |args: &[&str]| {
        Cli::try_parse_from(["narsor-cli", "image"].iter().chain(args)).map_err(|error| {
            assert_eq!(error.exit_code(), 2, "{args:?}");
            error.to_string()
        })
    };
    for command in ["build", "publish", "skip"] {
        parse(&[command, "--runtime", "automation"]).expect(command);
        for args in [vec![command], vec![command, "--runtime", "runtime.yaml"]] {
            let error = parse(&args).expect_err(command);
            assert!(error.contains("runner"), "{args:?}: {error}");
            assert!(error.contains("automation"), "{args:?}: {error}");
        }
    }
    parse(&["check", "--runtime", "runner", "--definition", "mine.yaml"]).expect("one runtime");
    parse(&["check", "--definition", "mine.yaml"]).expect_err("a file of no runtime");
}

#[test]
fn image_refresh_is_gone() {
    let error = Cli::try_parse_from(["narsor-cli", "image", "refresh"]).expect_err("removed");

    assert_eq!(error.exit_code(), 2);
}
