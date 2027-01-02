//! Refreshing the environment of an existing task (U8): the owner route
//! over HTTP in front of a real `ProtocolService` over a seeded catalogue.
//! The controller's part — fetching the published task image, assembling
//! the environment at a start and pinning it — is played with the
//! controller's own assembler over the same catalogue, as a local
//! controller in the Docker work mode.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use chrono::{Duration, Utc};
use narsor_api_client::api::token::TokenSource;
use narsor_api_client::api::{ApiClient, ClientError};
use narsor_controller_runtime::environment::requested_profile;
use narsor_engine::controller_protocol::{
    CommandsQuery, ControllerIdentity, DesiredCommand, EnvironmentRefreshResult, EnvironmentReport,
    OwnerCommandRequest, ProtocolError, ProtocolService, RefreshEnvironmentRequest,
    RefreshEnvironmentResponse,
};
use narsor_engine::domain::TaskId;
use narsor_engine::orchestration::{
    ControlPlane, ControllerReport, LeaseToken, Observation, ObservedSummary, OwnerCommand,
    OwnerRef, RunnerSnapshot, RunnerState, TaskEventKind, TaskRecord,
};
use narsor_engine::persistence::ServerStatePaths;
use narsor_protocol::controller::{
    ActiveRuntimeQuery, CreateTaskRequest, ImageCapability, LaunchRequest, PublishedTaskImage,
    RuntimeKey, RuntimeKind, TaskActionId, TaskImageRecord, TaskSummary,
};
use narsor_server::api::{start_with_services, ApiHandle, ApiServices};

const TASK: &str = "task-refresh";
const CONTROLLER: &str = "controller-local";
/// The Docker daemon of the controller and of its published images.
const DAEMON: &str = "daemon-local";

/// A seeded catalogue with a local backend, a service over it and the
/// owner API on a loopback port.
struct Fixture {
    _root: TempRoot,
    state: PathBuf,
    service: Arc<ProtocolService>,
    server: ApiHandle,
    client: ApiClient,
}

/// A temporary directory, removed when dropped.
struct TempRoot(PathBuf);

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Fixture {
    async fn new() -> Self {
        let root = std::env::temp_dir().join(format!("narsor-refresh-{}", uuid::Uuid::new_v4()));
        let state = root.join("state");
        let catalog = root.join("catalog");
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(&catalog).unwrap();
        let resolver = crate::environment_support::seeded_resolver(&state);
        let service = Arc::new(ProtocolService::new(
            ControlPlane::new(ServerStatePaths::new(&state)),
            resolver,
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
        crate::environment_support::publish(&state, &record(DAEMON, &[]));
        Self {
            _root: TempRoot(root),
            state,
            service,
            server,
            client,
        }
    }

    /// Creates the task over HTTP while the published task image has no
    /// component, starts it through a controller and loses its workload:
    /// the task is `Interrupted`, pinned without a component.
    async fn interrupted_task(&self) -> (TaskRecord, LeaseToken) {
        let lease = self.started_task().await;
        self.report(&lease, Observation::WorkloadLost { state_known: true });
        let record = self.record();
        assert_eq!(record.runner_state, RunnerState::Interrupted);
        assert!(record
            .launch_spec
            .pinned_environment()
            .unwrap()
            .image_components
            .is_empty());
        (record, lease)
    }

    /// Creates the task over HTTP and has a controller accept its start:
    /// the task holds its slot and runs. The lease comes back for later
    /// reports.
    async fn started_task(&self) -> LeaseToken {
        let lease = self.accepted_task().await;
        self.assemble(&lease).expect("the environment assembles");
        lease
    }

    /// [`Self::started_task`] before the controller pinned an environment.
    async fn accepted_task(&self) -> LeaseToken {
        self.accepted_task_of("wf").await
    }

    /// [`Self::accepted_task`] of the workflow `workflow`.
    async fn accepted_task_of(&self, workflow: &str) -> LeaseToken {
        self.client
            .create_control_task(&CreateTaskRequest {
                task_id: Some(TASK.to_string()),
                launch: LaunchRequest {
                    workflow_id: workflow.to_string(),
                    workflow_version: 1,
                    inputs: serde_json::json!({}),
                    workspaces: Default::default(),
                    profile: None,
                    harness: None,
                    resources: None,
                    ticket: None,
                    title: None,
                },
            })
            .await
            .expect("create the task");
        let lease = self
            .service
            .control_plane()
            .acquire_lease(CONTROLLER, Duration::days(1))
            .expect("acquire lease")
            .token();
        self.service.reschedule();
        self.report(&lease, Observation::StartAccepted);
        lease
    }

    /// What the controller holding `lease` does at a start: it reads the
    /// spec of the task's generation and, when the spec carries no
    /// environment, assembles one from the catalogue and pins it.
    fn assemble(&self, lease: &LeaseToken) -> Result<(), String> {
        let identity = ControllerIdentity {
            controller_id: CONTROLLER.to_string(),
        };
        let generation = self.record().generation;
        let spec = self
            .service
            .launch_spec(&identity, TASK, generation)
            .expect("the controller reads the spec");
        if spec.pinned_environment().is_some() {
            return Ok(());
        }
        let config = crate::environment_support::local_environment(Vec::new());
        let capability = ImageCapability::Docker {
            daemon_id: DAEMON.to_string(),
            user: crate::environment_support::TASK_USER,
        };
        let active = self
            .service
            .active_runtime(&ActiveRuntimeQuery {
                profile: Some(requested_profile(&spec).to_string()),
                task: Some(task_id()),
            })
            .expect("the active catalogue");
        let environment =
            narsor_controller_runtime::environment::assemble(&spec, &config, &capability, &active)
                .map_err(|problem| problem.to_string())?;
        self.service
            .report_environment(
                &identity,
                TASK,
                EnvironmentReport {
                    lease_epoch: lease.epoch,
                    generation,
                    environment: serde_json::to_value(environment).unwrap(),
                },
            )
            .expect("the environment is pinned");
        Ok(())
    }

    /// The owner resumes the task, and the controller holding `lease`
    /// starts it.
    async fn resume(&self, lease: &LeaseToken, key: &str) -> Result<(), String> {
        self.client
            .control_command(
                TASK,
                &OwnerCommandRequest {
                    command: OwnerCommand::Resume,
                    idempotency_key: key.to_string(),
                    expected_generation: Some(self.record().generation),
                    force: false,
                },
            )
            .await
            .expect("the task resumes");
        self.service.reschedule();
        if self.record().runner_state == RunnerState::Queued {
            self.report(lease, Observation::StartAccepted);
        }
        self.assemble(lease)
    }

    /// The task's events after `revision`.
    async fn events_after(&self, revision: u64) -> Vec<TaskEventKind> {
        self.client
            .control_events(TASK, revision)
            .await
            .unwrap()
            .into_iter()
            .map(|event| event.kind)
            .collect()
    }

    /// A report of the controller holding `lease` on the task at its
    /// current generation.
    fn report(&self, lease: &LeaseToken, observation: Observation) {
        self.service
            .control_plane()
            .report(ControllerReport {
                task_id: task_id(),
                lease: lease.clone(),
                desired_generation: self.record().generation,
                observation,
                resource: None,
                summary: ObservedSummary {
                    termination: None,
                    workload_present: true,
                    storage_present: true,
                    runner_status: None,
                    detail: None,
                    cause: None,
                    remaining: Vec::new(),
                },
                observed_at: Utc::now(),
            })
            .expect("controller report");
    }

    fn record(&self) -> TaskRecord {
        self.service.control_plane().task(&task_id()).unwrap()
    }

    /// The runner of the task's current launch reports that it runs an
    /// execution of the workflow.
    fn runner_reports_an_execution(&self) {
        let snapshot: RunnerSnapshot = serde_json::from_value(serde_json::json!({
            "snapshot_sequence": 1,
            "execution_status": "running",
            "execution_cursor": { "execution_id": "exec-1" },
            "event_cursor": 0,
            "safe_point": false,
            "observed_at": Utc::now(),
        }))
        .expect("a snapshot");
        self.service
            .control_plane()
            .record_runner_snapshot(&task_id(), "inc-1", self.record().generation, snapshot)
            .expect("record the snapshot");
    }

    /// The owner approves a new task image of the Docker daemon
    /// `daemon` with the components `components`.
    fn publish(&self, daemon: &str, components: &[&str]) {
        self.publish_record(record(daemon, components));
    }

    fn publish_record(&self, record: TaskImageRecord) -> PublishedTaskImage {
        crate::environment_support::publish(&self.state, &record);
        self.service
            .published_task_image(RuntimeKind::Runner)
            .expect("the image of the active version")
    }

    /// The controller's desired command for the task, read as it polls.
    async fn desired_command(&self) -> DesiredCommand {
        let identity = ControllerIdentity {
            controller_id: CONTROLLER.to_string(),
        };
        self.service
            .wait_for_commands(
                &identity,
                CommandsQuery {
                    wait_secs: Some(0),
                    since: None,
                },
            )
            .await
            .expect("desired commands")
            .commands
            .into_iter()
            .find(|command| command.task_id == task_id())
            .expect("a command for the task")
    }
}

/// The digest of the image a task of the fixture runs in now.
fn pinned_image(record: &TaskRecord) -> String {
    let environment = record.launch_spec.pinned_environment().expect("pinned");
    let image = environment.base_image.as_ref().expect("an image");
    image.pinned.clone()
}

/// A record of [`record`] without components whose image id is the digest
/// of `hex`.
fn record_of_image(hex: char) -> TaskImageRecord {
    let mut record = record(DAEMON, &[]);
    record.image = serde_json::from_value(serde_json::json!({
        "kind": "local",
        "id": crate::environment_support::digest(hex),
        "daemon_id": DAEMON,
    }))
    .unwrap();
    record
}

/// A task of the set `team` moves to the set's new task image at its
/// refresh, not to the owner's, and to the owner's once the set has no
/// runtime of its own any more.
#[tokio::test]
async fn a_refresh_moves_a_set_task_to_the_newest_image_of_its_runtime() {
    use crate::environment_support::{publish_runtime, unpublish_runtime};

    let fx = Fixture::new().await;
    let workflow = crate::environment_support::workflow_yaml("wf");
    crate::automation_support::write(&fx.state, "sets/team/workflows/wf.yaml", &workflow);
    crate::environment_support::register_set(&fx.state, "team");
    let team = RuntimeKey::of_set("team", RuntimeKind::Runner);
    publish_runtime(&fx.state, &team, &record_of_image('c'));
    let lease = fx.accepted_task_of("team/wf").await;
    fx.assemble(&lease).expect("the environment assembles");
    fx.report(&lease, Observation::WorkloadLost { state_known: true });
    let first = pinned_image(&fx.record());

    let mut pinned = Vec::new();
    for change in ["new team image", "team runtime removed"] {
        match change {
            "new team image" => publish_runtime(&fx.state, &team, &record_of_image('d')),
            _ => unpublish_runtime(&fx.state, &team),
        }
        fx.client
            .control_refresh_environment(TASK, &RefreshEnvironmentRequest::default())
            .await
            .expect("the refresh is accepted");
        fx.resume(&lease, change).await.expect("assembled");
        fx.report(&lease, Observation::WorkloadLost { state_known: true });
        pinned.push(pinned_image(&fx.record()));
    }

    let digest = crate::environment_support::digest;
    assert!(first.contains(&digest('c')), "{first}");
    assert!(pinned[0].contains(&digest('d')), "{}", pinned[0]);
    assert!(
        pinned[1].contains(&digest('a')),
        "the owner's: {}",
        pinned[1]
    );
    assert_eq!(fx.record().runtime.as_deref(), Some("team"));
    fx.server.shutdown().await;
}

fn task_id() -> TaskId {
    TaskId::parse(TASK).unwrap()
}

/// A record of a local image of the Docker daemon `daemon` with
/// `components`; the image id differs with the components.
fn record(daemon: &str, components: &[&str]) -> TaskImageRecord {
    let hex = if components.is_empty() { 'a' } else { 'b' };
    let components: Vec<_> = components
        .iter()
        .map(|name| {
            serde_json::json!({
                "name": name,
                "script_hash": crate::environment_support::digest('d'),
            })
        })
        .collect();
    serde_json::from_value(serde_json::json!({
        "version": 1,
        "image": {"kind": "local", "id": crate::environment_support::digest(hex), "daemon_id": daemon},
        "user": crate::environment_support::TASK_USER,
        "base": {"reference": "debian:trixie-slim"},
        "components": components,
        "definition_hash": "e".repeat(64),
    }))
    .unwrap()
}

#[tokio::test]
async fn a_refresh_pins_the_environment_assembled_at_the_next_start_and_names_the_owner() {
    let fx = Fixture::new().await;
    let (before, lease) = fx.interrupted_task().await;
    let old_identity = before
        .launch_spec
        .pinned_environment()
        .unwrap()
        .identity
        .clone();
    fx.publish(DAEMON, &["glab"]);

    // Another owner's task does not exist for them.
    let foreign = fx
        .service
        .refresh_environment(
            &OwnerRef::new("someone-else"),
            TASK,
            RefreshEnvironmentRequest::default(),
        )
        .unwrap_err();
    assert!(matches!(foreign, ProtocolError::NotFound), "{foreign:?}");

    // A requester named in the body is not the server's to believe.
    let response: RefreshEnvironmentResponse = reqwest::Client::new()
        .post(format!(
            "http://{}/control/v1/tasks/{TASK}/refresh-environment",
            fx.server.addr()
        ))
        .bearer_auth(fx.server.token())
        .json(&serde_json::json!({
            "expected_generation": before.generation,
            "requested_by": "someone-else",
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .expect("the refresh is accepted")
        .json()
        .await
        .unwrap();

    let generation = before.generation + 1;
    assert_eq!(
        response.outcome,
        EnvironmentRefreshResult::Requested { generation }
    );
    assert_eq!(response.task.generation, generation);
    let requested = fx.record();
    assert_eq!(requested.runner_state, RunnerState::Interrupted);
    assert!(requested.launch_spec.pinned_environment().is_none());
    assert_eq!(
        requested
            .environment_refresh_requested
            .and_then(|request| request.previous)
            .unwrap()
            .identity,
        old_identity,
        "the request keeps the old environment until the controller pins a new one"
    );
    let command = fx.desired_command().await;
    assert_eq!(command.generation, generation);
    assert_eq!(command.launch_digest, before.launch_spec.digest);

    fx.resume(&lease, "resume-1").await.expect("assembled");

    let new_identity = fx
        .record()
        .launch_spec
        .pinned_environment()
        .unwrap()
        .identity
        .clone();
    assert_ne!(new_identity, old_identity);
    let refreshed: Vec<_> = fx
        .events_after(requested.revision)
        .await
        .into_iter()
        .filter_map(|kind| match kind {
            TaskEventKind::EnvironmentRefreshed {
                requested_by,
                old_identity,
                new_identity,
                diff,
            } => Some((requested_by, old_identity, new_identity, diff)),
            _ => None,
        })
        .collect();
    let [(requested_by, reported_old, reported_new, diff)] = refreshed.as_slice() else {
        panic!("one refresh event: {refreshed:?}");
    };
    assert_eq!(requested_by, &before.owner);
    assert_eq!((reported_old, reported_new), (&old_identity, &new_identity));
    assert_eq!(diff.task_image_components.added, vec!["glab".to_string()]);

    // Nothing was published since: the next start says so.
    fx.report(&lease, Observation::WorkloadLost { state_known: true });
    let again = fx
        .client
        .control_refresh_environment(TASK, &RefreshEnvironmentRequest::default())
        .await
        .unwrap();
    assert!(matches!(
        again.outcome,
        EnvironmentRefreshResult::Requested { .. }
    ));
    let revision = fx.record().revision;
    fx.resume(&lease, "resume-2").await.expect("assembled");
    assert!(fx
        .events_after(revision)
        .await
        .contains(&TaskEventKind::EnvironmentUnchanged {
            requested_by: before.owner.clone(),
            identity: new_identity.clone(),
        }));
    assert_eq!(
        fx.record()
            .launch_spec
            .pinned_environment()
            .unwrap()
            .identity,
        new_identity
    );
    fx.server.shutdown().await;
}

/// A component with only a secret changes no image. Without it an open task
/// still has the secret until its refresh, so the summary of the task must
/// show it.
#[tokio::test]
async fn a_task_shows_that_it_still_has_the_secret_of_a_removed_component() {
    let fx = Fixture::new().await;
    let (_, lease) = fx.interrupted_task().await;
    let mut with_secret = record(DAEMON, &["database"]);
    with_secret.components[0].secrets = serde_json::from_value(serde_json::json!([
        { "name": "db-password", "env": "DB_PASSWORD" }
    ]))
    .unwrap();
    let mut without = with_secret.clone();
    without.components.clear();
    let with_secret = fx.publish_record(with_secret);
    fx.client
        .control_refresh_environment(TASK, &RefreshEnvironmentRequest::default())
        .await
        .unwrap();
    fx.resume(&lease, "resume-1").await.expect("assembled");
    fx.report(&lease, Observation::WorkloadLost { state_known: true });
    let task = fx.client.control_task(TASK).await.unwrap();
    let access = task.task_image_access.expect("the secrets of the task");
    assert!(!access.is_outdated(&with_secret.record));

    let without = fx.publish_record(without);

    assert_eq!(without.record.image, with_secret.record.image);
    assert!(access.is_outdated(&without.record));
    fx.server.shutdown().await;
}

#[tokio::test]
async fn a_second_start_keeps_the_pinned_environment_after_a_new_publication() {
    // The task ran a step before it was lost: a plain Start again, not the
    // one of a failed provisioning, which assembles the environment again.
    let fx = Fixture::new().await;
    let lease = fx.started_task().await;
    fx.runner_reports_an_execution();
    fx.report(&lease, Observation::WorkloadLost { state_known: true });
    let before = fx.record();
    assert_eq!(before.runner_state, RunnerState::Interrupted);
    let pinned = before.launch_spec.pinned_environment().unwrap().clone();
    fx.publish(DAEMON, &["glab"]);

    fx.resume(&lease, "resume-1")
        .await
        .expect("nothing to assemble");

    let after = fx.record();
    assert!(after.generation > before.generation);
    assert_eq!(after.launch_spec.pinned_environment(), Some(&pinned));
    fx.server.shutdown().await;
}

#[tokio::test]
async fn a_refresh_reads_no_image_and_the_controller_names_one_it_cannot_run_at_the_next_start() {
    let fx = Fixture::new().await;
    let (before, lease) = fx.interrupted_task().await;
    fx.publish("daemon-elsewhere", &["glab"]);

    let response = fx
        .client
        .control_refresh_environment(
            TASK,
            &RefreshEnvironmentRequest {
                expected_generation: Some(before.generation),
            },
        )
        .await
        .expect("the refresh is only a request");
    assert!(matches!(
        response.outcome,
        EnvironmentRefreshResult::Requested { .. }
    ));

    let problem = fx.resume(&lease, "resume-1").await.unwrap_err();
    assert!(problem.contains("daemon-elsewhere"), "{problem}");
    let record = fx.record();
    assert!(
        record.launch_spec.pinned_environment().is_none(),
        "nothing is pinned until the controller assembles an environment"
    );
    assert_eq!(
        record
            .environment_refresh_requested
            .and_then(|request| request.previous),
        before.launch_spec.pinned_environment().cloned(),
        "the request keeps the old environment"
    );
    fx.server.shutdown().await;
}

#[tokio::test]
async fn the_refresh_is_refused_for_a_running_task_and_accepted_once_the_workload_is_gone() {
    let fx = Fixture::new().await;
    let lease = fx.started_task().await;
    let offers_refresh = |task: &TaskSummary| {
        task.actions
            .iter()
            .flatten()
            .any(|offer| offer.id == TaskActionId::RefreshEnvironment)
    };

    let running = fx.client.control_task(TASK).await.unwrap();
    assert!(!offers_refresh(&running), "{:?}", running.actions);
    let refused = fx
        .client
        .control_refresh_environment(
            TASK,
            &RefreshEnvironmentRequest {
                expected_generation: Some(running.generation),
            },
        )
        .await
        .unwrap_err();
    let ClientError::Refused { code, message } = &refused else {
        panic!("a refusal with its reason: {refused:?}");
    };
    assert_eq!(code, "action_unavailable");
    assert!(message.contains("pause it"), "{message}");

    fx.report(&lease, Observation::WorkloadLost { state_known: true });
    let interrupted = fx.client.control_task(TASK).await.unwrap();
    // No runner reported an execution: a failed provisioning, whose Start
    // again assembles the environment itself (#308). An older client's
    // refresh is still accepted.
    assert!(!offers_refresh(&interrupted), "{:?}", interrupted.actions);
    let accepted = fx
        .client
        .control_refresh_environment(
            TASK,
            &RefreshEnvironmentRequest {
                expected_generation: Some(interrupted.generation),
            },
        )
        .await
        .expect("the offered refresh is accepted");
    assert!(matches!(
        accepted.outcome,
        EnvironmentRefreshResult::Requested { .. }
    ));
    fx.server.shutdown().await;
}

/// System-wide: a task refreshed and resumed through the real control plane
/// is accepted by the runner on the storage its first start initialized.
/// The runner's own spec fetch needs a running process, so the test serves
/// the spec as the controller reads it and drives the runner's check
/// ([`AcceptedReplacement::accept`]) and [`initialize`] on real storage.
#[tokio::test]
async fn a_refreshed_and_resumed_task_resumes_on_its_storage_with_the_new_spec() {
    use narsor_runner::runner::{
        initialize, AcceptedReplacement, GitClone, Initialization, LaunchPin, MountedSecrets,
        TaskStorage,
    };

    let fx = Fixture::new().await;
    let identity = ControllerIdentity {
        controller_id: CONTROLLER.to_string(),
    };
    // The spec a runner receives travels as JSON.
    let served = |generation: u64| {
        let spec = fx
            .service
            .launch_spec(&identity, TASK, generation)
            .expect("the controller reads the spec");
        serde_json::from_value(serde_json::to_value(&spec).unwrap()).unwrap()
    };
    let initialize_with = |storage: &TaskStorage, spec, replacement| {
        initialize(
            storage,
            &storage.store(),
            &task_id(),
            spec,
            replacement,
            &MountedSecrets::new(None),
            &GitClone::default(),
        )
    };

    // The first start initializes the storage from the sealed spec.
    let lease = fx.started_task().await;
    let first = served(fx.record().generation);
    let storage = TaskStorage::new(fx.state.join("task-storage"));
    storage.prepare().unwrap();
    assert_eq!(
        initialize_with(&storage, &first, None).unwrap(),
        Initialization::Fresh
    );
    let marker = storage.marker().unwrap().expect("the marker");
    fx.report(&lease, Observation::WorkloadLost { state_known: true });

    // The owner refreshes with a catalogue that adds a component and resumes.
    fx.publish(DAEMON, &["glab"]);
    fx.client
        .control_refresh_environment(TASK, &RefreshEnvironmentRequest::default())
        .await
        .expect("the refresh is accepted");
    fx.resume(&lease, "resume-refreshed")
        .await
        .expect("assembled");
    let command = fx.desired_command().await;
    let new = served(command.generation);
    assert_eq!(new.digest, command.launch_digest);
    let environment = new.pinned_environment().unwrap();
    assert_eq!(environment.image_components[0].name, "glab");

    // The runner on the storage: its copy misses the environment the
    // controller pinned, and the served spec is accepted as an environment
    // refresh of it.
    let copy = storage
        .store()
        .load_task_launch_spec(&task_id())
        .unwrap()
        .expect("the storage's copy");
    let pin = LaunchPin {
        launch: &command.launch_digest,
        environment: Some(&environment.identity),
    };
    assert!(pin.check(&copy).is_err());
    let replacement = AcceptedReplacement::accept(&copy, &new, pin)
        .expect("the served spec is an environment refresh of the copy");
    assert_eq!(
        initialize_with(&storage, &new, Some(&replacement)).unwrap(),
        Initialization::Resumed
    );

    assert_eq!(
        storage.store().load_task_launch_spec(&task_id()).unwrap(),
        Some(new.clone())
    );
    let moved = storage.marker().unwrap().expect("the marker");
    assert_eq!(moved, marker.for_launch(&new.digest));
    fx.server.shutdown().await;
}

/// `PUT …/environment` pins only what the lease holder assembled for the
/// task's current generation of a controller spec; every other report is
/// refused with its code and leaves the task as it was.
#[tokio::test]
async fn an_environment_report_is_refused_unless_the_lease_holder_pins_the_current_generation() {
    use narsor_engine::domain::{
        ResolvedEnvironment, ResourceProfile, TaskLaunchSpec, TaskWorkspace,
    };
    use narsor_engine::orchestration::NewTask;

    let fx = Fixture::new().await;
    let lease = fx.accepted_task().await;
    let generation = fx.record().generation;
    let old_task = TaskId::parse("task-old").unwrap();
    fx.service
        .control_plane()
        .create_task(NewTask::new(
            old_task.clone(),
            OwnerRef::new("owner"),
            TaskLaunchSpec::new(
                "wf",
                1,
                serde_json::json!({}),
                TaskWorkspace::none(),
                ResolvedEnvironment::harness_only("claude-code"),
                ResourceProfile::new(1000, 2048),
            ),
        ))
        .expect("a task created before Phase B");
    let old_generation = fx
        .service
        .control_plane()
        .task(&old_task)
        .unwrap()
        .generation;
    let environment = ResolvedEnvironment::harness_only("claude-code");
    let mut tampered = environment.clone();
    tampered.harness = "codex".to_string();
    let holder = CONTROLLER;
    let cases = [
        (
            "a lease epoch that is not the current one",
            holder,
            TASK,
            lease.epoch + 1,
            generation,
            &environment,
            "stale_lease",
        ),
        (
            "a controller without the lease",
            "controller-other",
            TASK,
            lease.epoch,
            generation,
            &environment,
            "lease_not_held",
        ),
        (
            "an identity that does not match the content",
            holder,
            TASK,
            lease.epoch,
            generation,
            &tampered,
            "invalid_launch_spec",
        ),
        (
            "a stale generation",
            holder,
            TASK,
            lease.epoch,
            generation - 1,
            &environment,
            "stale_generation",
        ),
        (
            "a spec the server assembled",
            holder,
            "task-old",
            lease.epoch,
            old_generation,
            &environment,
            "invalid_launch_spec",
        ),
    ];
    for (case, controller, task, lease_epoch, generation, environment, expected) in cases {
        let task_id = TaskId::parse(task).unwrap();
        let before = fx.service.control_plane().task(&task_id).unwrap();

        let refused = fx
            .service
            .report_environment(
                &ControllerIdentity {
                    controller_id: controller.to_string(),
                },
                task,
                EnvironmentReport {
                    lease_epoch,
                    generation,
                    environment: serde_json::to_value(environment).unwrap(),
                },
            )
            .expect_err(case);

        let code = match &refused {
            ProtocolError::BadRequest { code, .. } | ProtocolError::Conflict { code, .. } => *code,
            other => panic!("{case}: {other:?}"),
        };
        assert_eq!(code, expected, "{case}: {refused:?}");
        assert_eq!(
            fx.service.control_plane().task(&task_id).unwrap(),
            before,
            "{case}"
        );
    }
    // The same report from the lease holder at the current generation pins.
    fx.service
        .report_environment(
            &ControllerIdentity {
                controller_id: holder.to_string(),
            },
            TASK,
            EnvironmentReport {
                lease_epoch: lease.epoch,
                generation,
                environment: serde_json::to_value(&environment).unwrap(),
            },
        )
        .expect("pinned");
}

#[tokio::test]
async fn start_again_of_a_failed_provisioning_assembles_the_environment_again() {
    // #308: one retry also takes what changed in the catalog. An older
    // client's Resume is the same Start again here, so it refreshes too.
    for command in [OwnerCommand::Start, OwnerCommand::Resume] {
        start_again_assembles_the_environment_again(command).await;
    }
}

async fn start_again_assembles_the_environment_again(command: OwnerCommand) {
    let fx = Fixture::new().await;
    let (before, lease) = fx.interrupted_task().await;
    assert!(
        before.runner.is_none(),
        "no execution: a failed provisioning"
    );
    fx.publish(DAEMON, &["glab"]);

    fx.client
        .control_command(
            TASK,
            &OwnerCommandRequest {
                command,
                idempotency_key: "start-again".to_string(),
                expected_generation: Some(before.generation),
                force: false,
            },
        )
        .await
        .unwrap_or_else(|error| panic!("{command:?}: start again is accepted: {error:?}"));
    fx.service.reschedule();
    if fx.record().runner_state == RunnerState::Queued {
        fx.report(&lease, Observation::StartAccepted);
    }
    fx.assemble(&lease).expect("assembled");

    let refreshed = fx
        .events_after(before.revision)
        .await
        .into_iter()
        .any(|kind| matches!(kind, TaskEventKind::EnvironmentRefreshed { .. }));
    assert!(
        refreshed,
        "{command:?}: the start assembled the environment again"
    );
    assert_eq!(fx.record().runner_state, RunnerState::Provisioning);
}

#[tokio::test]
async fn a_repeated_start_again_of_a_failed_provisioning_gets_its_receipt() {
    // The answer to the first send was lost; the client sends the same
    // decision again with the same key and generation. The first send's
    // environment refresh moved the generation on, yet the repeat is
    // answered with the stored receipt, not refused as a reused key.
    for command in [OwnerCommand::Start, OwnerCommand::Resume] {
        repeated_start_again_gets_its_receipt(command).await;
    }
}

async fn repeated_start_again_gets_its_receipt(command: OwnerCommand) {
    let fx = Fixture::new().await;
    let (before, _lease) = fx.interrupted_task().await;
    let request = OwnerCommandRequest {
        command,
        idempotency_key: "start-again".to_string(),
        expected_generation: Some(before.generation),
        force: false,
    };

    let first = fx
        .client
        .control_command(TASK, &request)
        .await
        .expect("start again is accepted");
    let repeat = fx
        .client
        .control_command(TASK, &request)
        .await
        .unwrap_or_else(|error| panic!("{command:?}: the repeat gets the receipt: {error:?}"));

    assert!(!first.replayed);
    assert!(repeat.replayed, "{command:?}");
    assert_eq!(repeat.receipt, first.receipt);
}
