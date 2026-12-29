//! The assembler against the answers of a server.

use std::path::PathBuf;

use narsor_model::domain::{
    EnvironmentRequest, GitIdentity, ImageSource, ProfileRequest, ResolvedEnvironment,
    ResourceProfile, SecretDelivery, TaskLaunchSpec, TaskRepository, TaskRepositorySource,
    TaskWorkspace,
};
use narsor_protocol::controller::{
    ActiveRuntime, ImageCapability, ImageUser, PublishedTaskImage, TaskImageRecord,
    TaskImageReference,
};

use super::*;

/// A directory in the temp directory, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("narsor-env-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).expect("temp dir");
        Self(path)
    }

    fn mkdir(&self, relative: &str) -> String {
        let path = self.0.join(relative);
        std::fs::create_dir_all(&path).expect("dir");
        path.display().to_string()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn pinned(name: &str, hex: char) -> String {
    format!("ghcr.io/acme/{name}@sha256:{}", hex.to_string().repeat(64))
}

const PROFILE: &str = "version: 2\nsecrets:\n  - { name: github-token, env: GH_TOKEN, tool: gh }\n";

const USER: ImageUser = ImageUser {
    uid: 1000,
    gid: 1000,
};

const DAEMON: &str = "daemon-1";

/// The text of the profile `id` in the catalogue of these tests.
fn profile_text(id: &str) -> Option<String> {
    match id {
        "dev" => Some(PROFILE.to_string()),
        "tools" => Some("version: 1\ntools: [gh, kubectl]\n".to_string()),
        "plain-secret" => Some("version: 1\nsecrets: [github-token]\n".to_string()),
        "broken" => Some("version: [".to_string()),
        _ => None,
    }
}

/// A published record of `image` with the component `glab` at
/// `glab_version`, which has a secret.
fn record(image: TaskImageReference, glab_version: &str) -> TaskImageRecord {
    serde_json::from_value(serde_json::json!({
        "version": 1,
        "image": image,
        "user": "1000:1000",
        "base": {"reference": "debian:trixie-slim"},
        "components": [{
            "name": "glab",
            "version": glab_version,
            "script_hash": format!("sha256:{}", "d".repeat(64)),
            "secrets": [{"name": "gitlab-token", "env": "GITLAB_TOKEN"}],
        }],
        "definition_hash": "e".repeat(64),
    }))
    .expect("a record")
}

fn registry_record(glab_version: &str) -> TaskImageRecord {
    record(
        TaskImageReference::Registry {
            reference: pinned("task-image", 'a'),
        },
        glab_version,
    )
}

fn local_record() -> TaskImageRecord {
    record(
        TaskImageReference::Local {
            id: format!("sha256:{}", "f".repeat(64)),
            daemon_id: DAEMON.to_string(),
        },
        "1.52.0",
    )
}

fn spec(workspace: TaskWorkspace, profile: &str, required: bool) -> TaskLaunchSpec {
    TaskLaunchSpec::for_controller(
        "wf",
        1,
        serde_json::json!({}),
        workspace,
        EnvironmentRequest {
            profile: Some(ProfileRequest {
                id: profile.to_string(),
                required,
            }),
            default_harness: Some("claude-code".to_string()),
            ..EnvironmentRequest::default()
        },
    )
}

/// A controller's configuration with the image capability it reports.
#[derive(Clone)]
struct Controller {
    config: EnvironmentConfig,
    capability: ImageCapability,
}

impl Controller {
    fn assemble(
        &self,
        spec: &TaskLaunchSpec,
        record: Option<&TaskImageRecord>,
    ) -> Result<ResolvedEnvironment, EnvironmentProblem> {
        let active = ActiveRuntime {
            profile: profile_text(requested_profile(spec)),
            image: record.map(|record| PublishedTaskImage {
                generation: 1,
                published_at: chrono::Utc::now(),
                record: record.clone(),
            }),
            ..ActiveRuntime::default()
        };
        assemble(spec, &self.config, &self.capability, &active)
    }
}

fn local(roots: Vec<PathBuf>, capability: ImageCapability) -> Controller {
    Controller {
        config: EnvironmentConfig {
            kind: ControllerKind::Local {
                workspace_roots: roots,
            },
            secret_locator: SecretLocator::ByName,
        },
        capability,
    }
}

fn process(roots: Vec<PathBuf>) -> Controller {
    local(roots, ImageCapability::None)
}

fn docker() -> Controller {
    local(
        Vec::new(),
        ImageCapability::Docker {
            daemon_id: DAEMON.to_string(),
            user: USER,
        },
    )
}

fn kubernetes(runtime_bundle: Option<String>) -> Controller {
    let default = ResourceProfile::new(1000, 2048);
    Controller {
        config: EnvironmentConfig {
            kind: ControllerKind::Images {
                resources: ResourceLimits {
                    default,
                    max: default,
                },
                runtime_bundle,
            },
            secret_locator: SecretLocator::InSecret("narsor-task-secrets".to_string()),
        },
        capability: ImageCapability::Registry { user: USER },
    }
}

/// The runtime bundle of a release: each release has its own digest.
fn bundle(version: &str) -> String {
    let hex = if version == "1.5.0" { '5' } else { '6' };
    format!(
        "ghcr.io/narsor/runtime:{version}@sha256:{}",
        hex.to_string().repeat(64)
    )
}

fn folder(name: &str, path: String) -> TaskWorkspace {
    TaskWorkspace::single(TaskRepository::new(
        name,
        TaskRepositorySource::Local { path },
    ))
}

fn secret_names(environment: &ResolvedEnvironment) -> Vec<&str> {
    environment
        .secrets
        .iter()
        .map(|secret| secret.name.as_str())
        .collect()
}

#[test]
fn the_local_process_mode_takes_nothing_from_the_published_record() {
    let host = TempDir::new();
    let code = host.mkdir("projects/app");
    let config = process(vec![host.0.join("projects")]);
    let task = spec(folder("app", code), "dev", true);

    let environment = config.assemble(&task, Some(&local_record())).unwrap();

    assert!(environment.identity_is_valid());
    assert!(environment.base_image.is_none() && environment.runtime_bundle.is_none());
    assert!(environment.task_image.is_none() && environment.image_components.is_empty());
    assert_eq!(
        secret_names(&environment),
        ["github-token"],
        "only the profile's"
    );
    assert_eq!(
        config.assemble(&task, None).expect("no record is needed"),
        environment
    );
}

/// A record that an older version stored has tool images and secrets of the
/// image's own. The secrets still reach every task until the next
/// publication; the tool images reach none.
#[test]
fn a_record_stored_before_the_update_still_delivers_the_secrets_of_the_image() {
    let mut stored = serde_json::to_value(local_record()).unwrap();
    stored["tools"] = serde_json::json!({"gh": pinned("tools/gh", 'c')});
    stored["secrets"] = serde_json::json!([{"name": "db-password", "env": "DB_PASSWORD"}]);
    let stored: TaskImageRecord = serde_json::from_value(stored).unwrap();

    let environment = docker()
        .assemble(&spec(TaskWorkspace::none(), "dev", true), Some(&stored))
        .unwrap();

    assert_eq!(
        secret_names(&environment),
        ["db-password", "github-token", "gitlab-token"]
    );
    assert_eq!(
        environment.secrets[0].delivery,
        SecretDelivery::Env("DB_PASSWORD".to_string())
    );
    assert!(environment.tools.is_empty());
}

#[test]
fn the_local_docker_mode_pins_its_own_daemons_image_with_its_components() {
    let environment = docker()
        .assemble(
            &spec(TaskWorkspace::none(), "dev", true),
            Some(&local_record()),
        )
        .unwrap();

    let base = environment
        .base_image
        .as_ref()
        .expect("the published image");
    let id = format!("sha256:{}", "f".repeat(64));
    assert_eq!(base.source, ImageSource::PublishedTaskImage);
    assert_eq!(
        (base.pinned.as_str(), base.digest.as_str()),
        (id.as_str(), id.as_str())
    );
    assert!(environment.runtime_bundle.is_none());
    let glab = &environment.image_components[0];
    assert_eq!(glab.version.as_deref(), Some("1.52.0"));
    assert_eq!(secret_names(&environment), ["github-token", "gitlab-token"]);
    assert_eq!(environment.secrets[1].key, "gitlab-token");
}

/// Covers AE9: the bundle comes from the controller's configuration, so a
/// new task and a refreshed one run the runner of the configured release.
#[test]
fn a_kubernetes_task_pins_the_published_image_and_the_configured_bundle() {
    let task = spec(TaskWorkspace::none(), "dev", true);
    let config = kubernetes(Some(bundle("1.5.0")));
    let older = config
        .assemble(&task, Some(&registry_record("1.52.0")))
        .unwrap();

    let config = kubernetes(Some(bundle("1.6.0")));
    let newer = config
        .assemble(&task, Some(&registry_record("1.53.0")))
        .unwrap();

    let base = newer.base_image.as_ref().expect("the published image");
    assert_eq!(base.source, ImageSource::PublishedTaskImage);
    assert_eq!(base.pinned, pinned("task-image", 'a'));
    let runtime = newer.runtime_bundle.as_ref().expect("the bundle");
    assert_eq!(runtime.reference, bundle("1.6.0"));
    assert_eq!(runtime.source, ImageSource::RuntimeBundle);
    let github = newer
        .secrets
        .iter()
        .find(|secret| secret.name == "github-token")
        .expect("the profile's secret");
    assert_eq!(github.key, "narsor-task-secrets/github-token");
    assert_eq!(github.delivery, SecretDelivery::Env("GH_TOKEN".to_string()));
    assert_eq!(
        task_resources(&task, &config.config).unwrap(),
        Some(ResourceProfile::new(1000, 2048))
    );
    let diff = older.diff(&newer);
    assert_eq!(diff.task_image_components.changed, ["glab 1.52.0 → 1.53.0"]);
    assert_eq!(
        diff.runtime_bundle.and_then(|change| change.after),
        Some(runtime.pinned.clone())
    );
}

/// A record in the format of a push: the tag stays in the reference, and the
/// pinned form is still `repository@digest`.
#[test]
fn a_kubernetes_task_keeps_the_tag_of_a_published_image_in_its_reference() {
    let task = spec(TaskWorkspace::none(), "dev", true);
    let tagged = format!(
        "ghcr.io/acme/narsor-runner-image:runner-abc@sha256:{}",
        "a".repeat(64)
    );
    let record = record(
        TaskImageReference::Registry {
            reference: tagged.clone(),
        },
        "1.52.0",
    );

    let environment = kubernetes(Some(bundle("1.5.0")))
        .assemble(&task, Some(&record))
        .unwrap();

    let base = environment
        .base_image
        .as_ref()
        .expect("the published image");
    assert_eq!(base.reference, tagged);
    assert_eq!(base.pinned, pinned("narsor-runner-image", 'a'));
    assert_eq!(base.pull_reference(), tagged);
}

/// An environment assembled before, with the sealed definition of
/// `runtime.yaml`, and one that pins the published image: a refresh lists
/// the component as changed and the base image as new.
#[test]
fn a_refresh_from_a_sealed_definition_to_the_published_image_lists_the_change() {
    let stored = include_str!(
        "../../../../tests/fixtures/persisted/launch_spec_local_sealed_task_image_before_published_image.json"
    );
    let stored: TaskLaunchSpec = serde_json::from_str(stored).unwrap();

    let newer = docker()
        .assemble(
            &spec(TaskWorkspace::none(), "dev", true),
            Some(&local_record()),
        )
        .unwrap();

    let diff = stored.pinned_environment().unwrap().diff(&newer);
    assert_eq!(diff.task_image_components.changed, ["glab"]);
    assert!(diff
        .base_image
        .is_some_and(|change| change.before.is_none()));
}

#[test]
fn an_environment_that_cannot_be_assembled_names_what_is_missing() {
    let host = TempDir::new();
    let inside = host.mkdir("projects/app");
    let outside = host.mkdir("elsewhere");
    let local_git = |path: String| {
        TaskWorkspace::single(TaskRepository::new(
            "app",
            TaskRepositorySource::Git(Box::new(GitIdentity {
                repository: None,
                remote_url: path,
                commit: String::new(),
                git_ref: None,
                ref_origin: None,
                credential: None,
            })),
        ))
    };
    let roots = vec![host.0.join("projects")];
    let with_bundle = kubernetes(Some(bundle("1.6.0")));
    let registry = registry_record("1.53.0");
    let mut other_user = registry_record("1.53.0");
    other_user.user = ImageUser { uid: 501, gid: 20 };
    let mut other_daemon = local_record();
    other_daemon.image = TaskImageReference::Local {
        id: format!("sha256:{}", "f".repeat(64)),
        daemon_id: "daemon-2".to_string(),
    };
    let none = TaskWorkspace::none;
    /// (case, config, workspace, profile, record, texts the problem names)
    type Case<'a> = (
        &'a str,
        Controller,
        TaskWorkspace,
        &'a str,
        Option<TaskImageRecord>,
        &'a [&'a str],
    );
    let cases: Vec<Case> = vec![
        (
            "no published image on kubernetes",
            with_bundle.clone(),
            none(),
            "dev",
            None,
            &["no task image is published"],
        ),
        (
            "a local image id on kubernetes",
            with_bundle.clone(),
            none(),
            "dev",
            Some(local_record()),
            &["local image", "client.image.registry"],
        ),
        (
            "an image built for another user",
            with_bundle.clone(),
            none(),
            "dev",
            Some(other_user.clone()),
            &[
                "501:20",
                "runs tasks as 1000:1000",
                "narsor-cli catalog approve`",
            ],
        ),
        (
            "an image built for another user in the docker mode",
            docker(),
            none(),
            "dev",
            Some(other_user),
            &["runs tasks as 1000:1000"],
        ),
        (
            "a local image of another daemon",
            docker(),
            none(),
            "dev",
            Some(other_daemon),
            &["daemon-2", "this controller cannot run"],
        ),
        (
            "kubernetes without a runtime bundle",
            kubernetes(None),
            none(),
            "dev",
            Some(registry.clone()),
            &["NARSOR_RUNTIME_BUNDLE", "runtime_bundle"],
        ),
        (
            "a runtime bundle without a digest",
            kubernetes(Some("ghcr.io/narsor/runtime:1.6.0".to_string())),
            none(),
            "dev",
            Some(registry.clone()),
            &["runtime bundle", "digest"],
        ),
        (
            "a profile of an older version with tools (AE10)",
            docker(),
            none(),
            "tools",
            Some(local_record()),
            &[
                "profile 'tools'",
                "add 'gh' as a component of runtime-runner",
                "add 'kubectl' as a component of runtime-runner",
            ],
        ),
        (
            "a profile that is no YAML",
            process(roots.clone()),
            none(),
            "broken",
            None,
            &["profile 'broken' cannot be read"],
        ),
        (
            "a required profile that is not defined",
            process(roots.clone()),
            none(),
            "someone",
            None,
            &["profile 'someone'"],
        ),
        (
            "a local folder outside the allowed roots",
            process(roots.clone()),
            folder("app", outside.clone()),
            "dev",
            Some(registry.clone()),
            &["outside every directory"],
        ),
        (
            "a local Git repository outside the allowed roots",
            process(roots.clone()),
            local_git(outside),
            "dev",
            Some(registry.clone()),
            &["outside every directory"],
        ),
        (
            "a local folder named through '..'",
            process(roots.clone()),
            folder(
                "app",
                host.0.join("projects/app/../app").display().to_string(),
            ),
            "dev",
            Some(registry.clone()),
            &["not a canonical path"],
        ),
        (
            "a local folder on kubernetes",
            with_bundle,
            folder("app", inside),
            "dev",
            Some(registry),
            &["local folder"],
        ),
    ];
    for (case, config, workspace, profile, record, expected) in cases {
        let problem = config
            .assemble(&spec(workspace, profile, true), record.as_ref())
            .expect_err(case)
            .to_string();

        for text in expected {
            assert!(problem.contains(text), "{case}: {problem}");
        }
    }
    // The implicit default profile may be absent: it is then empty.
    let environment = process(roots)
        .assemble(&spec(TaskWorkspace::none(), "default", false), None)
        .expect("the empty default profile");
    assert_eq!(environment.profile.version, 0);
}

#[test]
fn a_plain_profile_secret_is_refused_with_the_new_shape() {
    let problem = process(Vec::new())
        .assemble(&spec(TaskWorkspace::none(), "plain-secret", true), None)
        .unwrap_err()
        .to_string();

    for text in ["github-token", "env:", "file:"] {
        assert!(problem.contains(text), "{text}: {problem}");
    }
}
