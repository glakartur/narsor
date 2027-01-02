//! `narsor-cli task archive TASK --force` against a served control plane:
//! the owner archives a stuck task in any state, the CLI waits for the
//! controller to confirm the deletion and reports what remains when it does
//! not. The test plays the controller.

use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::Utc;
use narsor::cli::remote::{force_archive, ForceArchive};
use narsor_api_client::api::token::TokenSource;
use narsor_api_client::api::ApiClient;
use narsor_engine::controller_protocol::{ProtocolService, LOCAL_OWNER};
use narsor_engine::domain::TaskId;
use narsor_engine::orchestration::{
    BackendLease, ControlPlane, ControllerReport, NewTask, Observation, ObservedSummary, OwnerRef,
    RunnerState, SchedulingPolicy,
};
use narsor_engine::persistence::ServerStatePaths;
use narsor_protocol::controller::{RemainingResource, ResourcePart};
use narsor_server::api::{start_with_services, ApiHandle, ApiServices};

const CONTROLLER: &str = "controller-a";

/// A served control plane, a client of its owner, and the lease of the
/// controller the test plays.
struct Fixture {
    root: PathBuf,
    service: Arc<ProtocolService>,
    _server: ApiHandle,
    client: ApiClient,
    lease: BackendLease,
}

impl Fixture {
    async fn new() -> Self {
        let root = std::env::temp_dir().join(format!("narsor-force-{}", uuid::Uuid::new_v4()));
        let state = root.join("state");
        fs::create_dir_all(&state).unwrap();
        let service = Arc::new(ProtocolService::new(
            ControlPlane::new(ServerStatePaths::new(&state)),
            crate::environment_support::seeded_resolver(&state),
        ));
        let server = start_with_services(ApiServices {
            control: Some(Arc::clone(&service)),
            ..ApiServices::default()
        })
        .await
        .expect("start the server");
        let client = ApiClient::remote(
            &format!("http://{}", server.addr()),
            TokenSource::Static(server.token().to_string()),
        )
        .expect("a loopback client");
        let lease = service
            .control_plane()
            .acquire_lease(CONTROLLER, chrono::Duration::days(1))
            .unwrap();
        Self {
            root,
            service,
            _server: server,
            client,
            lease,
        }
    }

    /// A task of `owner` whose Pod a quota refused: the controller took the
    /// start over, then lost the workload before any runner reported.
    fn failed_provisioning(&self, id: &str, owner: &str) -> TaskId {
        let task_id = TaskId::parse(id).unwrap();
        let control = self.service.control_plane();
        control
            .create_task(NewTask::new(
                task_id.clone(),
                OwnerRef::new(owner),
                crate::task_history::launch_spec(),
            ))
            .unwrap();
        control
            .schedule(&SchedulingPolicy {
                max_concurrent_tasks: Some(16),
                ..SchedulingPolicy::default()
            })
            .unwrap();
        self.report(&task_id, Observation::StartAccepted, Vec::new(), None);
        self.report(
            &task_id,
            Observation::WorkloadLost { state_known: true },
            Vec::new(),
            Some("the Pod was refused: exceeded quota"),
        );
        let record = control.task(&task_id).unwrap();
        assert!(
            !record.runner_state.is_archival() && record.resources_may_exist,
            "{:?}",
            record.runner_state
        );
        task_id
    }

    fn report(
        &self,
        task_id: &TaskId,
        observation: Observation,
        remaining: Vec<RemainingResource>,
        detail: Option<&str>,
    ) {
        let control = self.service.control_plane();
        control
            .report(ControllerReport {
                task_id: task_id.clone(),
                lease: self.lease.token(),
                desired_generation: control.task(task_id).unwrap().generation,
                observation,
                resource: None,
                summary: ObservedSummary {
                    termination: None,
                    workload_present: false,
                    storage_present: !remaining.is_empty(),
                    runner_status: None,
                    detail: detail.map(str::to_string),
                    cause: None,
                    remaining,
                },
                observed_at: Utc::now(),
            })
            .expect("controller report");
    }

    fn task(&self, task_id: &TaskId) -> narsor_engine::orchestration::TaskRecord {
        self.service.control_plane().task(task_id).unwrap()
    }

    /// The forced archive of `id`, given `yes`, waiting `wait`; what it
    /// said, and its result.
    async fn force(
        &self,
        id: &str,
        yes: bool,
        wait: Duration,
        ask: Option<&mut dyn FnMut(&str) -> narsor::cli::commands::Result<bool>>,
    ) -> (Vec<String>, narsor::cli::commands::Result<()>) {
        let said = Mutex::new(Vec::new());
        let mut say = |line: &str| said.lock().unwrap().push(line.to_string());
        let result = force_archive(
            &self.client,
            ForceArchive {
                task_id: id.to_string(),
                idempotency_key: None,
                expected_generation: None,
                yes,
                wait,
            },
            ask,
            &mut say,
        )
        .await;
        (said.into_inner().unwrap(), result)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[tokio::test]
async fn a_forced_archive_waits_until_the_controller_confirms_the_deletion() {
    // Covers AE1: no runner was ever involved.
    let fx = Arc::new(Fixture::new().await);
    let task = fx.failed_provisioning("task-1", LOCAL_OWNER);
    let controller = {
        let fx = Arc::clone(&fx);
        let task = task.clone();
        tokio::spawn(async move {
            while fx.task(&task).runner_state != RunnerState::Archiving {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            fx.report(&task, Observation::ResourcesDeleted, Vec::new(), None);
        })
    };

    let (said, result) = fx
        .force("task-1", true, Duration::from_secs(10), None)
        .await;

    controller.await.unwrap();
    result.unwrap_or_else(|error| panic!("{}: {said:?}", error.message));
    let record = fx.task(&task);
    assert_eq!(record.runner_state, RunnerState::Archived);
    assert!(record.archive.expect("a tombstone").forced);
    assert!(
        said.iter().any(|line| line.contains("archived")),
        "{said:?}"
    );
}

#[tokio::test]
async fn a_forced_archive_that_times_out_reports_and_fails() {
    // Covers AE4.
    let fx = Fixture::new().await;
    let task = fx.failed_provisioning("task-1", LOCAL_OWNER);
    fx.force("task-1", true, Duration::ZERO, None).await;
    fx.report(
        &task,
        Observation::Status,
        vec![RemainingResource {
            part: ResourcePart::Storage,
            name: "PVC narsor-task-1-storage".into(),
            removal: Some("kubectl -n narsor delete pvc narsor-task-1-storage".into()),
        }],
        Some("archive incomplete: permission denied"),
    );

    // A repeat on the archiving task sends nothing and waits again.
    let receipts = fx.task(&task).commands.len();
    let (_, result) = fx
        .force("task-1", false, Duration::from_secs(1), None)
        .await;

    let error = result.expect_err("the deletion is not confirmed");
    assert_ne!(error.exit_code, 0);
    for needle in [
        "still archiving",
        "PVC narsor-task-1-storage",
        "kubectl -n narsor delete pvc narsor-task-1-storage",
        "archive incomplete: permission denied",
    ] {
        assert!(
            error.message.contains(needle),
            "{needle}: {}",
            error.message
        );
    }
    let record = fx.task(&task);
    assert_eq!(record.runner_state, RunnerState::Archiving);
    assert_eq!(record.commands.len(), receipts);
}

#[tokio::test]
async fn without_a_terminal_and_without_yes_nothing_is_sent() {
    // Covers AE5.
    let fx = Fixture::new().await;
    let task = fx.failed_provisioning("task-1", LOCAL_OWNER);
    let before = fx.task(&task);

    let (_, result) = fx
        .force("task-1", false, Duration::from_secs(1), None)
        .await;

    let error = result.expect_err("refused");
    assert!(error.message.contains("--yes"), "{}", error.message);
    let after = fx.task(&task);
    assert_eq!(
        (after.revision, after.commands.len()),
        (before.revision, before.commands.len())
    );
}

#[tokio::test]
async fn a_no_to_the_question_sends_nothing() {
    let fx = Fixture::new().await;
    let task = fx.failed_provisioning("task-1", LOCAL_OWNER);
    let before = fx.task(&task).revision;
    let mut asked = Vec::new();
    let mut ask = |question: &str| {
        asked.push(question.to_string());
        Ok(false)
    };

    let (_, result) = fx
        .force("task-1", false, Duration::from_secs(1), Some(&mut ask))
        .await;

    assert!(result.is_err());
    assert_eq!(asked.len(), 1);
    assert!(asked[0].contains("task-1"), "{asked:?}");
    assert_eq!(fx.task(&task).revision, before);
}

#[tokio::test]
async fn a_task_of_another_owner_is_not_found_before_any_question() {
    // Covers AE6.
    let fx = Fixture::new().await;
    let task = fx.failed_provisioning("task-1", "oidc:https://issuer|someone-else");
    let before = fx.task(&task).revision;
    let mut asked = 0;
    let mut ask = |_: &str| {
        asked += 1;
        Ok(true)
    };

    let (_, result) = fx
        .force("task-1", false, Duration::from_secs(1), Some(&mut ask))
        .await;

    assert_eq!(
        result.expect_err("not found").message,
        "Task 'task-1' not found."
    );
    assert_eq!(asked, 0);
    assert_eq!(fx.task(&task).revision, before);
}

#[tokio::test]
async fn a_repeat_on_an_archived_task_says_so_and_sends_nothing() {
    let fx = Fixture::new().await;
    let task = fx.failed_provisioning("task-1", LOCAL_OWNER);
    fx.force("task-1", true, Duration::ZERO, None).await;
    fx.report(&task, Observation::ResourcesDeleted, Vec::new(), None);
    let receipts = fx.task(&task).commands.len();

    let (said, result) = fx
        .force("task-1", false, Duration::from_secs(1), None)
        .await;

    result.expect("an archived task is done");
    assert!(
        said.iter().any(|line| line.contains("already archived")),
        "{said:?}"
    );
    assert_eq!(fx.task(&task).commands.len(), receipts);
}
