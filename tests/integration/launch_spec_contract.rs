//! The engine's launch spec must pass the controller's validation: both read
//! the same envelope from `narsor-protocol`.

use narsor_controller_runtime::backend::validate_launch_input;
use narsor_engine::domain::{
    EnvironmentRequest, ImageDigest, ImageSource, ProfileRequest, ResolvedEnvironment,
    ResolvedImage, ResourceProfile, TaskLaunchSpec, TaskWorkspace,
};
use narsor_engine::workflow::load_from_str;
use narsor_protocol::controller::LaunchRequest;
use narsor_protocol::launch::{
    LaunchSpecEnvelope, STORED_ONLY_LAUNCH_SPEC_VERSION, TASK_LAUNCH_SPEC_VERSION,
};

fn plain() -> TaskLaunchSpec {
    TaskLaunchSpec::new(
        "wf",
        1,
        serde_json::json!({}),
        TaskWorkspace::none(),
        ResolvedEnvironment::harness_only("claude-code"),
        ResourceProfile::new(1000, 2048),
    )
}

fn labelled() -> TaskLaunchSpec {
    plain().with_labels(Some("NAR-12".into()), Some("Zmiana API".into()))
}

fn with_definition() -> TaskLaunchSpec {
    let mut spec = labelled();
    spec.definition = Some(serde_json::json!({"id": "wf"}));
    spec.digest = spec.compute_digest();
    spec
}

fn accepted(spec: &TaskLaunchSpec) {
    let value = serde_json::to_value(spec).unwrap();
    assert_eq!(validate_launch_input(&value), Ok(()));
}

#[test]
fn a_spec_without_labels_passes_controller_validation() {
    accepted(&plain());
}

#[test]
fn a_spec_with_ticket_and_title_passes_controller_validation() {
    accepted(&labelled());
}

#[test]
fn a_spec_with_a_definition_snapshot_passes_controller_validation() {
    accepted(&with_definition());
}

/// A controller spec with every optional field set, its environment not yet
/// assembled. The historic `base_image`, which only a stored spec carries, is
/// set by hand.
fn controller_spec() -> TaskLaunchSpec {
    let digest = ImageDigest::parse(format!("sha256:{}", "a".repeat(64))).unwrap();
    let base_image = ResolvedImage {
        reference: "ghcr.io/acme/dev:1".into(),
        pinned: format!("ghcr.io/acme/dev@{digest}"),
        digest,
        source: ImageSource::Workflow {
            workflow: "wf".into(),
        },
    };
    let mut spec = TaskLaunchSpec::for_controller(
        "wf",
        1,
        serde_json::json!({}),
        TaskWorkspace::none(),
        EnvironmentRequest {
            profile: Some(ProfileRequest {
                id: "dev".into(),
                required: true,
            }),
            harness: Some("codex".into()),
            default_harness: Some("claude-code".into()),
            resources: Some(ResourceProfile::new(1000, 2048)),
        },
    );
    spec.base_image = Some(base_image);
    spec.with_labels(Some("NAR-12".into()), Some("Zmiana API".into()))
}

/// Fails when a field is added to `TaskLaunchSpec` only. The new field must
/// be set to a non-default value in `with_definition` or `controller_spec`
/// above, or `Serialize` skips it and this test cannot see it.
#[test]
fn every_serialized_key_exists_in_the_envelope() {
    let mut controller = controller_spec();
    controller.definition = Some(serde_json::json!({"id": "wf"}));
    controller.digest = controller.compute_digest();
    let pinned = controller.with_environment(ResolvedEnvironment::harness_only("codex"));
    for spec in [with_definition(), pinned] {
        let value = serde_json::to_value(spec).unwrap();
        // `deny_unknown_fields` makes this parse fail on any key the
        // envelope does not know.
        let envelope: LaunchSpecEnvelope = serde_json::from_value(value).unwrap();
        assert!(
            envelope.ticket.is_some() && envelope.title.is_some() && envelope.definition.is_some()
        );
    }
}

/// A controller spec passes the controller's validation before and after its
/// environment is pinned, and reads back as it was written.
#[test]
fn a_controller_spec_passes_controller_validation_with_and_without_an_environment() {
    let sealed = controller_spec();
    let pinned = sealed
        .clone()
        .with_environment(ResolvedEnvironment::harness_only("codex"));
    for spec in [sealed, pinned] {
        accepted(&spec);
        let read: TaskLaunchSpec =
            serde_json::from_value(serde_json::to_value(&spec).unwrap()).unwrap();
        assert_eq!(read, spec);
        assert!(read.digest_is_valid());
    }
}

fn launch_request(workspaces: serde_json::Value) -> serde_json::Value {
    let mut value = serde_json::json!({
        "workflow_id": "wf",
        "workflow_version": 1,
        "inputs": {"code": "app"},
    });
    if !workspaces.is_null() {
        value["workspaces"] = workspaces;
    }
    value
}

#[test]
fn a_launch_request_without_workspaces_serializes_exactly_as_before() {
    let plain = launch_request(serde_json::Value::Null);
    let request: LaunchRequest = serde_json::from_value(plain.clone()).unwrap();
    assert!(request.workspaces.is_empty());
    assert_eq!(serde_json::to_value(&request).unwrap(), plain);
}

#[test]
fn a_launch_request_carries_a_choice_per_workspace() {
    let with =
        launch_request(serde_json::json!({"code": {"repository": "app", "branch": "develop"}}));
    let request: LaunchRequest = serde_json::from_value(with.clone()).unwrap();
    assert_eq!(
        request.workspaces["code"].branch.as_deref(),
        Some("develop")
    );
    assert_eq!(serde_json::to_value(&request).unwrap(), with);
}

#[test]
fn a_launch_request_with_the_former_branches_key_is_refused() {
    let former = launch_request(serde_json::Value::Null);
    let mut former = former;
    former["branches"] = serde_json::json!({"code": "develop"});
    assert!(serde_json::from_value::<LaunchRequest>(former).is_err());
}

fn sealed_with(definition_yaml: &str) -> TaskLaunchSpec {
    let definition = load_from_str(definition_yaml).expect("the definition loads");
    TaskLaunchSpec::new(
        definition.id.clone(),
        definition.version,
        serde_json::json!({}),
        TaskWorkspace::none(),
        ResolvedEnvironment::harness_only("claude-code"),
        ResourceProfile::new(1000, 2048),
    )
    .with_definition(&definition)
    .expect("the definition serializes")
}

/// A sealed definition writes the current spec version, sealed in the
/// digest, and this build reads the spec back unchanged.
#[test]
fn a_sealed_definition_writes_the_current_spec_version() {
    let spec = sealed_with(include_str!("../fixtures/v2/exit.yaml"));

    assert_eq!(spec.version, TASK_LAUNCH_SPEC_VERSION);
    accepted(&spec);
    let read: TaskLaunchSpec =
        serde_json::from_value(serde_json::to_value(&spec).unwrap()).expect("this build reads it");
    assert_eq!(read, spec);
    assert!(
        read.digest_is_valid(),
        "the version is sealed in the digest"
    );
}

/// A spec written by the code from before per-step images were removed,
/// with the digest it was sealed with. Stored tasks keep verifying: the
/// environment still serializes the empty `step_images` map, so neither the
/// environment identity nor the content digest changes.
#[test]
fn a_spec_stored_before_step_images_were_removed_still_verifies() {
    let stored = include_str!("../fixtures/persisted/launch_spec_before_step_images_removal.json");
    let pinned = serde_json::from_str::<serde_json::Value>(stored).unwrap()["digest"]
        .as_str()
        .unwrap()
        .to_owned();

    let spec: TaskLaunchSpec = serde_json::from_str(stored).expect("the stored spec loads");

    assert!(spec.digest_is_valid());
    assert_eq!(spec.check_pinned_digest(&pinned), Ok(()));
    accepted(&spec);
}

/// A spec written by the code from before per-step images were removed, for
/// a workflow whose step named its own image (source kind `step`). Its
/// `step_images` entry is kept as stored, so the environment identity and
/// the pinned digest still match.
#[test]
fn a_spec_stored_with_a_step_image_before_the_removal_still_verifies() {
    let stored =
        include_str!("../fixtures/persisted/launch_spec_with_step_images_before_removal.json");
    let pinned = serde_json::from_str::<serde_json::Value>(stored).unwrap()["digest"]
        .as_str()
        .unwrap()
        .to_owned();

    let spec: TaskLaunchSpec = serde_json::from_str(stored).expect("the stored spec loads");

    assert!(spec.digest_is_valid());
    assert_eq!(spec.check_pinned_digest(&pinned), Ok(()));
    accepted(&spec);
}

/// Specs written by older versions, which resolved a base image on the
/// server: one per historic image source (`repository`, `workflow`) and spec
/// version. Both sources are only read now, never written. Stored tasks keep
/// verifying and are written back byte for byte, so their pinned digest
/// never changes.
#[test]
fn a_spec_stored_with_a_repository_or_workflow_image_verifies_and_round_trips() {
    let cases = [
        (
            include_str!("../fixtures/persisted/launch_spec_v4_with_repository_image.json"),
            STORED_ONLY_LAUNCH_SPEC_VERSION,
            ImageSource::Repository {
                repository: "app".into(),
            },
        ),
        (
            include_str!("../fixtures/persisted/launch_spec_v5_with_repository_image.json"),
            TASK_LAUNCH_SPEC_VERSION,
            ImageSource::Repository {
                repository: "app".into(),
            },
        ),
        (
            include_str!("../fixtures/persisted/launch_spec_v5_with_workflow_image.json"),
            TASK_LAUNCH_SPEC_VERSION,
            ImageSource::Workflow {
                workflow: "on-app".into(),
            },
        ),
    ];
    for (stored, version, source) in cases {
        let pinned = serde_json::from_str::<serde_json::Value>(stored).unwrap()["digest"]
            .as_str()
            .unwrap()
            .to_owned();

        let spec: TaskLaunchSpec = serde_json::from_str(stored).expect("the stored spec loads");

        assert_eq!(spec.version, version);
        assert!(spec.digest_is_valid(), "{source:?}");
        assert_eq!(spec.check_pinned_digest(&pinned), Ok(()));
        let image = spec.pinned_environment().unwrap().base_image.as_ref();
        assert_eq!(image.map(|image| &image.source), Some(&source));
        assert_eq!(
            serde_json::to_string_pretty(&spec).unwrap() + "\n",
            stored,
            "written back byte for byte"
        );
        accepted(&spec);
    }
}

/// Specs written before environments pinned the published task image: a
/// local one with the sealed `task_image` definition (components, scripts,
/// secrets and `home`) and a Kubernetes one with the built task image as its
/// base and the runtime bundle of `runtime.yaml`. Both are only read now.
/// The third one is from before profiles lost their `tools`: a local task of
/// a published image, with its components, a secret of the image's own and a
/// tool image. Stored tasks keep verifying and are written back byte for
/// byte.
#[test]
fn a_spec_stored_with_an_older_form_of_the_task_image_verifies_and_round_trips() {
    let cases = [
        include_str!(
            "../fixtures/persisted/launch_spec_local_sealed_task_image_before_published_image.json"
        ),
        include_str!(
            "../fixtures/persisted/launch_spec_kubernetes_task_image_and_bundle_before_published_image.json"
        ),
        include_str!(
            "../fixtures/persisted/launch_spec_local_published_image_with_components_and_tools_before_tools_removal.json"
        ),
    ];
    for stored in cases {
        let pinned = serde_json::from_str::<serde_json::Value>(stored).unwrap()["digest"]
            .as_str()
            .unwrap()
            .to_owned();

        let spec: TaskLaunchSpec = serde_json::from_str(stored).expect("the stored spec loads");

        assert!(spec.digest_is_valid());
        assert_eq!(spec.check_pinned_digest(&pinned), Ok(()));
        assert!(spec.pinned_environment().unwrap().identity_is_valid());
        assert_eq!(
            serde_json::to_string_pretty(&spec).unwrap() + "\n",
            stored,
            "written back byte for byte"
        );
        accepted(&spec);
    }
}
