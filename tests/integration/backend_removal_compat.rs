//! Stored data written before the backend id was removed (plan
//! `2026-12-12-1522-refactor-one-server-one-backend`, U1).
//!
//! The fixtures in `tests/fixtures/persisted/*_before_backend_removal.*`
//! were written by the code that still kept a backend id in every record
//! and assembled the task environment on the server. These tests must keep
//! passing while those fields are removed: old data directories have to
//! load, and every stored launch spec has to keep its digest and
//! environment identity.

use std::fs;

use chrono::Duration;
use narsor_controller_runtime::backend::validate_launch_input;
use narsor_engine::auth::{ControllerCredential, ControllerKey};
use narsor_engine::controller_protocol::credentials::{
    ControllerAuthenticator, CredentialStore, EnrollmentRecord,
};
use narsor_engine::controller_protocol::ProtocolService;
use narsor_engine::domain::{TaskId, TaskLaunchSpec, TaskRepositorySource};
use narsor_engine::orchestration::{
    BackendLease, CommandRequest, ControlPlane, ControllerReport, Observation, ObservedSummary,
    OwnerCommand, OwnerRef, RunnerState, SchedulingPolicy,
};
use narsor_engine::persistence::ServerStatePaths;

const KUBERNETES_SPEC: &str = include_str!(
    "../fixtures/persisted/launch_spec_kubernetes_two_secrets_before_backend_removal.json"
);
const LOCAL_SPEC: &str =
    include_str!("../fixtures/persisted/launch_spec_local_secrets_before_backend_removal.json");
const TASK_RECORD: &str =
    include_str!("../fixtures/persisted/task_record_before_backend_removal.json");
const LEASE: &str = include_str!("../fixtures/persisted/backend_lease_before_backend_removal.json");
const CONTROLLER_RECORD: &str =
    include_str!("../fixtures/persisted/controller_record_before_backend_removal.json");
const ENROLLMENT_RECORD: &str =
    include_str!("../fixtures/persisted/enrollment_record_before_backend_removal.json");

/// A temporary server state root that deletes itself.
struct StateRoot(std::path::PathBuf);

impl StateRoot {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("narsor-compat-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&path).expect("state root");
        Self(path)
    }

    fn paths(&self) -> ServerStatePaths {
        ServerStatePaths::new(&self.0)
    }

    fn place(&self, file: std::path::PathBuf, content: &str) {
        fs::create_dir_all(file.parent().expect("a parent")).expect("parent folder");
        fs::write(file, content).expect("write the fixture");
    }
}

impl Drop for StateRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// The stored spec loads, and its pinned digest, its content digest and
/// its environment identity all still verify.
fn assert_verifies(spec: &TaskLaunchSpec, stored: &serde_json::Value) {
    let pinned = stored["digest"].as_str().expect("a pinned digest");
    assert!(spec.digest_is_valid());
    assert_eq!(spec.check_pinned_digest(pinned), Ok(()));
    assert!(spec.pinned_environment().unwrap().identity_is_valid());
    assert_eq!(
        spec.pinned_environment().unwrap().identity,
        stored["environment"]["identity"].as_str().unwrap()
    );
    assert_eq!(
        validate_launch_input(&serde_json::to_value(spec).unwrap()),
        Ok(())
    );
}

/// Every stored spec, with secrets and a clone credential that name a
/// backend, still verifies. The Kubernetes one, with keys of two Secrets,
/// must also save back byte for byte, or it stops verifying once a field
/// moves.
#[test]
fn stored_launch_specs_verify_and_a_kubernetes_spec_saves_back_byte_for_byte() {
    let task_record: serde_json::Value = serde_json::from_str(TASK_RECORD).unwrap();
    for (name, stored) in [
        ("kubernetes", serde_json::from_str(KUBERNETES_SPEC).unwrap()),
        ("local", serde_json::from_str(LOCAL_SPEC).unwrap()),
        ("task record", task_record["launch_spec"].clone()),
    ] {
        let stored: serde_json::Value = stored;
        let secrets = stored["environment"]["secrets"].as_array().unwrap();
        assert!(!secrets.is_empty(), "{name}: no secret reference");
        assert!(secrets.iter().all(|secret| secret["backend"].is_string()));
        let credential = &stored["workspace"]["repositories"][0]["source"]["credential"];
        assert!(credential["backend"].is_string(), "{name}: no credential");
        let spec: TaskLaunchSpec = serde_json::from_value(stored.clone())
            .unwrap_or_else(|error| panic!("{name}: the stored spec does not load: {error}"));
        assert_verifies(&spec, &stored);
    }

    let spec: TaskLaunchSpec = serde_json::from_str(KUBERNETES_SPEC).expect("the spec loads");

    let saved = serde_json::to_string_pretty(&spec).unwrap() + "\n";

    assert_eq!(saved, KUBERNETES_SPEC);
    let keys: Vec<&str> = spec
        .pinned_environment()
        .unwrap()
        .secrets
        .iter()
        .map(|secret| secret.key.as_str())
        .collect();
    assert_eq!(keys, ["narsor-anthropic/api-key", "narsor-github/token"]);
    let Some(TaskRepositorySource::Git(identity)) = spec
        .workspace
        .primary()
        .map(|repository| &repository.source)
    else {
        panic!("a Git workspace");
    };
    let credential = identity.credential.as_ref().expect("a clone credential");
    assert_eq!(credential.key, "narsor-github/token");
    let reloaded: TaskLaunchSpec = serde_json::from_str(&saved).unwrap();
    assert_verifies(&reloaded, &serde_json::from_str(KUBERNETES_SPEC).unwrap());
}

/// Reports `observation` on `task` at its current generation.
fn report(control: &ControlPlane, task: &TaskId, lease: &BackendLease, observation: Observation) {
    control
        .report(ControllerReport {
            task_id: task.clone(),
            lease: lease.token(),
            desired_generation: control.task(task).unwrap().generation,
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
            observed_at: chrono::Utc::now(),
        })
        .unwrap_or_else(|error| panic!("{observation:?}: {error}"));
}

/// Covers AE7: a task stored with a backend id is listed, admitted, resumed
/// and archived on the server's one queue, under a lease taken at the
/// server's location while the old per-backend lease file is ignored.
#[test]
fn a_task_stored_with_a_backend_id_runs_its_whole_life_on_the_one_queue() {
    let root = StateRoot::new();
    let paths = root.paths();
    // The task last heard from a controller of the old per-backend lease at
    // epoch 3: a new lease must not start below it.
    let mut stored: serde_json::Value = serde_json::from_str(TASK_RECORD).unwrap();
    stored["last_report_epoch"] = 3.into();
    root.place(
        paths.orchestration_task_file("task-active"),
        &stored.to_string(),
    );
    let old_lease = paths.orchestration_dir().join("backends/k8s/lease.json");
    root.place(old_lease.clone(), LEASE);
    let control = ControlPlane::new(paths.clone());
    let task = TaskId::parse("task-active").unwrap();

    let listed: Vec<_> = control.list_tasks().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].task_id, task);
    assert_eq!(
        listed[0].owner,
        OwnerRef::new("oidc:https://issuer.example|owner")
    );
    let old: BackendLease = serde_json::from_str(LEASE).expect("the old lease loads");
    assert_eq!((old.controller_id.as_str(), old.epoch), ("ctl-fixture", 1));

    let lease = control
        .acquire_lease("ctl-new", Duration::minutes(5))
        .expect("the old per-backend lease does not hold the server's");
    assert_eq!(lease.epoch, 4, "above every epoch the tasks know");
    assert!(paths.controller_lease_file().is_file());
    assert_eq!(fs::read_to_string(&old_lease).unwrap(), LEASE, "ignored");
    control
        .schedule(&SchedulingPolicy {
            max_concurrent_tasks: Some(1),
            ..SchedulingPolicy::default()
        })
        .unwrap();
    report(&control, &task, &lease, Observation::StartAccepted);
    report(&control, &task, &lease, Observation::RunnerReady);
    report(
        &control,
        &task,
        &lease,
        Observation::WorkloadLost { state_known: true },
    );
    let resumed = control
        .command(&task, CommandRequest::new(OwnerCommand::Resume, "resume-1"))
        .expect("the owner resumes it");
    assert_eq!(resumed.task.runner_state, RunnerState::Provisioning);
    control
        .command(
            &task,
            CommandRequest::new(OwnerCommand::Archive, "archive-1"),
        )
        .expect("the owner archives it");
    report(&control, &task, &lease, Observation::ResourcesDeleted);

    let archived = control.task(&task).unwrap();
    assert_eq!(archived.runner_state, RunnerState::Archived);
    // Saved with no backend id, and its launch spec still verifies.
    assert!(archived.launch_spec.digest_is_valid());
    assert!(archived
        .launch_spec
        .pinned_environment()
        .unwrap()
        .identity_is_valid());
    let saved: serde_json::Value = serde_json::from_slice(
        &fs::read(control.store().task_dir(&task).join("task.json")).unwrap(),
    )
    .unwrap();
    assert!(saved["assignment"].get("backend_id").is_none(), "{saved}");
    assert_eq!(
        saved["launch_spec"]["environment"]["secrets"][0]["backend"], "k8s",
        "the hashed secret reference keeps its stored bytes"
    );
    let service = ProtocolService::new(
        control.clone(),
        crate::environment_support::seeded_resolver(&root.0),
    );
    let listed = service
        .list_tasks_where(&archived.owner, Some(true))
        .unwrap()
        .tasks;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].task_id, task);
    let headers = fs::read_dir(paths.orchestration_archive_headers_dir())
        .unwrap()
        .map(|file| fs::read_to_string(file.unwrap().path()).unwrap())
        .collect::<String>();
    assert!(headers.contains("task-active"), "{headers}");
    assert!(!headers.contains("backend_id"), "{headers}");
}

/// The controller and enrollment records stored with a backend id load,
/// and the identity still authenticates.
#[test]
fn a_controller_identity_enrolled_for_a_backend_still_authenticates() {
    let root = StateRoot::new();
    let paths = root.paths();
    let controller_id = "ctl-18dcc5dc2916404f8410a8a5284e6ee1";
    // The stored shape as written, with a key this test holds the private
    // half of.
    let key = ControllerKey::generate();
    let mut stored: serde_json::Value = serde_json::from_str(CONTROLLER_RECORD).unwrap();
    assert_eq!(stored["backend_id"], "k8s");
    stored["public_key"] = key.public_key().into();
    root.place(
        paths.controller_record_file(controller_id),
        &stored.to_string(),
    );
    let credentials = CredentialStore::new(ControlPlane::new(paths));
    let credential = ControllerCredential::new(controller_id.to_string(), key);

    let authorization = credential.authorization("GET", "/controller/v1/commands", b"");
    let identity = credentials
        .authenticate_controller(&narsor_engine::auth::pop::SignedRequest {
            authorization: Some(&authorization),
            method: "GET",
            path_and_query: "/controller/v1/commands",
            body: b"",
        })
        .expect("the identity authenticates");
    assert_eq!(identity.controller_id, controller_id);
    let controller = credentials.controller(controller_id).unwrap().unwrap();
    assert_eq!(controller.name.as_deref(), Some("cluster-controller"));
    assert!(controller.revoked_at.is_none());

    let enrollment: EnrollmentRecord =
        serde_json::from_str(ENROLLMENT_RECORD).expect("the enrollment record loads");
    assert_eq!(enrollment.controller_id.as_deref(), Some(controller_id));
    assert!(enrollment.redeemed_at.is_some());
}
