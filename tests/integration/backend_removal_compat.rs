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

use narsor_controller_runtime::backend::validate_launch_input;
use narsor_engine::controller_protocol::credentials::{CredentialStore, EnrollmentRecord};
use narsor_engine::domain::{TaskId, TaskLaunchSpec, TaskRepositorySource};
use narsor_engine::orchestration::store::ArchiveRow;
use narsor_engine::orchestration::{BackendLease, ControlPlane, OwnerRef};
use narsor_engine::persistence::ServerStatePaths;

const KUBERNETES_SPEC: &str = include_str!(
    "../fixtures/persisted/launch_spec_kubernetes_two_secrets_before_backend_removal.json"
);
const LOCAL_SPEC: &str =
    include_str!("../fixtures/persisted/launch_spec_local_secrets_before_backend_removal.json");
const TASK_RECORD: &str =
    include_str!("../fixtures/persisted/task_record_before_backend_removal.json");
const ARCHIVE_INDEX: &str =
    include_str!("../fixtures/persisted/archive_index_before_backend_removal.jsonl");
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
    assert!(spec.environment.identity_is_valid());
    assert_eq!(
        spec.environment.identity,
        stored["environment"]["identity"].as_str().unwrap()
    );
    assert_eq!(
        validate_launch_input(&serde_json::to_value(spec).unwrap()),
        Ok(())
    );
}

#[test]
fn launch_specs_stored_with_backend_scoped_secrets_still_verify() {
    let task_record: serde_json::Value = serde_json::from_str(TASK_RECORD).unwrap();
    for (name, stored) in [
        ("kubernetes", serde_json::from_str(KUBERNETES_SPEC).unwrap()),
        ("local", serde_json::from_str(LOCAL_SPEC).unwrap()),
        ("task record", task_record["launch_spec"].clone()),
    ] {
        let stored: serde_json::Value = stored;
        // The fixture holds the shapes under test: secret references and a
        // clone credential that name a backend.
        let secrets = stored["environment"]["secrets"].as_array().unwrap();
        assert!(!secrets.is_empty(), "{name}: no secret reference");
        assert!(secrets.iter().all(|secret| secret["backend"].is_string()));
        let credential = &stored["workspace"]["repositories"][0]["source"]["credential"];
        assert!(credential["backend"].is_string(), "{name}: no credential");

        let spec: TaskLaunchSpec = serde_json::from_value(stored.clone())
            .unwrap_or_else(|error| panic!("{name}: the stored spec does not load: {error}"));

        assert_verifies(&spec, &stored);
    }
}

/// Two references to keys of two Kubernetes Secrets, one of them also the
/// clone credential: a load and a save must write the same bytes, or the
/// stored task stops verifying once a field moves.
#[test]
fn a_kubernetes_spec_with_secrets_from_two_secrets_saves_back_byte_for_byte() {
    let spec: TaskLaunchSpec = serde_json::from_str(KUBERNETES_SPEC).expect("the spec loads");

    let saved = serde_json::to_string_pretty(&spec).unwrap() + "\n";

    assert_eq!(saved, KUBERNETES_SPEC);
    let keys: Vec<&str> = spec
        .environment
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

#[test]
fn orchestration_records_stored_with_a_backend_id_still_load() {
    let root = StateRoot::new();
    let paths = root.paths();
    root.place(paths.orchestration_task_file("task-active"), TASK_RECORD);

    let record = ControlPlane::new(paths)
        .task(&TaskId::parse("task-active").unwrap())
        .expect("the stored task record loads");
    assert_eq!(record.task_id.as_str(), "task-active");
    assert_eq!(
        record.owner,
        OwnerRef::new("oidc:https://issuer.example|owner")
    );
    assert!(record.launch_spec.digest_is_valid());

    let rows: Vec<ArchiveRow> = ARCHIVE_INDEX
        .lines()
        .map(|line| serde_json::from_str(line).expect("the archive row loads"))
        .collect();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].task_id.as_str(), "task-archived");
    assert_eq!(rows[0].position_key, 1_797_076_800_000_001);

    let lease: BackendLease = serde_json::from_str(LEASE).expect("the lease loads");
    assert_eq!(
        (lease.controller_id.as_str(), lease.epoch),
        ("ctl-fixture", 1)
    );
}

#[test]
fn controller_and_enrollment_records_stored_with_a_backend_id_still_load() {
    let root = StateRoot::new();
    let paths = root.paths();
    let controller_id = "ctl-18dcc5dc2916404f8410a8a5284e6ee1";
    root.place(
        paths.controller_record_file(controller_id),
        CONTROLLER_RECORD,
    );

    let controller = CredentialStore::new(ControlPlane::new(paths))
        .controller(controller_id)
        .expect("the stored controller record loads")
        .expect("the controller exists");
    assert_eq!(controller.name.as_deref(), Some("cluster-controller"));
    assert!(controller.public_key.is_some());
    assert!(controller.revoked_at.is_none());

    let enrollment: EnrollmentRecord =
        serde_json::from_str(ENROLLMENT_RECORD).expect("the enrollment record loads");
    assert_eq!(enrollment.controller_id.as_deref(), Some(controller_id));
    assert!(enrollment.redeemed_at.is_some());
}
