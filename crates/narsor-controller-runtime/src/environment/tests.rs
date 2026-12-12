//! The assembler against a catalogue on disk.

use std::path::{Path, PathBuf};

use narsor_model::domain::{
    EnvironmentRequest, GitIdentity, ImageSource, ProfileRequest, ResourceProfile, SecretDelivery,
    TaskLaunchSpec, TaskRepository, TaskRepositorySource, TaskWorkspace,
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

    fn write(&self, relative: &str, text: &str) {
        let path = self.0.join(relative);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        std::fs::write(path, text).expect("write");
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

/// A catalogue with a profile `dev` and a runtime catalogue whose task image
/// has base `base`.
fn catalogue(base: &str) -> TempDir {
    let root = TempDir::new();
    root.write("profiles/dev.yaml", PROFILE);
    root.write(
        "runtime/runtime.yaml",
        &format!(
            "bundle: {}\ntask_image:\n  base: {base}\n  secrets: [{{ name: db-password, env: DB_PASSWORD }}]\n",
            pinned("runtime", 'b')
        ),
    );
    root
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

fn local(catalog: &Path, roots: Vec<PathBuf>) -> EnvironmentConfig {
    EnvironmentConfig {
        catalog_dir: catalog.to_path_buf(),
        catalog_layout: CatalogLayout::Tree,
        kind: ControllerKind::Local {
            workspace_roots: roots,
        },
        secret_locator: SecretLocator::ByName,
    }
}

fn kubernetes(catalog: &Path) -> EnvironmentConfig {
    let default = ResourceProfile::new(1000, 2048);
    EnvironmentConfig {
        catalog_dir: catalog.to_path_buf(),
        catalog_layout: CatalogLayout::Tree,
        kind: ControllerKind::Images {
            resources: ResourceLimits {
                default,
                max: default,
            },
        },
        secret_locator: SecretLocator::InSecret("narsor-task-secrets".to_string()),
    }
}

fn folder(name: &str, path: String) -> TaskWorkspace {
    TaskWorkspace::single(TaskRepository::new(
        name,
        TaskRepositorySource::Local { path },
    ))
}

#[test]
fn a_local_controller_seals_the_task_image_and_keys_secrets_by_name() {
    let catalog = catalogue("debian:trixie-slim");
    let host = TempDir::new();
    let code = host.mkdir("projects/app");
    let config = local(&catalog.0, vec![host.0.join("projects")]);

    let environment = assemble(&spec(folder("app", code), "dev", true), &config).unwrap();

    assert!(environment.identity_is_valid());
    assert!(environment.base_image.is_none() && environment.runtime_bundle.is_none());
    let task_image = environment.task_image.as_ref().expect("sealed task image");
    assert_eq!(task_image.base.reference, "debian:trixie-slim");
    assert_eq!(environment.harness, "claude-code");
    assert_eq!(environment.profile.id, "dev");
    let names: Vec<_> = environment
        .secrets
        .iter()
        .map(|s| s.name.as_str())
        .collect();
    assert_eq!(
        names,
        ["github-token"],
        "the task image's own secrets travel sealed"
    );
    assert_eq!(environment.secrets[0].key, "github-token");
}

#[test]
fn a_kubernetes_controller_pins_images_and_keys_secrets_in_its_task_secret() {
    // The ConfigMap's flat keys, as the Kubernetes controller mounts them.
    let catalog = catalogue(&pinned("base", 'a'));
    let flat = TempDir::new();
    let copy = |from: &str, to: &str| {
        flat.write(to, &std::fs::read_to_string(catalog.0.join(from)).unwrap());
    };
    copy("runtime/runtime.yaml", "runtime.yaml");
    copy("profiles/dev.yaml", "profile-dev.yaml");
    let config = EnvironmentConfig {
        catalog_layout: CatalogLayout::Flat,
        ..kubernetes(&flat.0)
    };
    let spec = spec(TaskWorkspace::none(), "dev", true);

    let environment = assemble(&spec, &config).unwrap();

    let base = environment.base_image.as_ref().expect("base image");
    assert_eq!(base.source, ImageSource::GlobalTaskImage);
    assert_eq!(base.pinned, pinned("base", 'a'));
    assert!(environment.runtime_bundle.is_some());
    assert!(environment.task_image.is_none());
    let github = environment
        .secrets
        .iter()
        .find(|secret| secret.name == "github-token")
        .expect("the profile's secret");
    assert_eq!(github.key, "narsor-task-secrets/github-token");
    assert_eq!(github.delivery, SecretDelivery::Env("GH_TOKEN".to_string()));
    assert_eq!(github.tool, "gh");
    let database = environment
        .secrets
        .iter()
        .find(|secret| secret.name == "db-password")
        .expect("the task image's secret");
    assert_eq!(database.key, "narsor-task-secrets/db-password");
    assert_eq!(
        task_resources(&spec, &config).unwrap(),
        Some(ResourceProfile::new(1000, 2048))
    );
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
    type Case = (
        &'static str,
        &'static str,
        TaskWorkspace,
        &'static str,
        bool,
        &'static str,
    );
    let cases: Vec<Case> = vec![
        (
            "image without a digest on kubernetes",
            "kubernetes",
            TaskWorkspace::none(),
            "dev",
            true,
            "debian:trixie-slim",
        ),
        (
            "a required profile that is not defined",
            "local",
            TaskWorkspace::none(),
            "someone",
            true,
            "profile 'someone'",
        ),
        (
            "a local folder outside the allowed roots",
            "local",
            folder("app", outside.clone()),
            "dev",
            true,
            "outside every directory",
        ),
        (
            "a local Git repository outside the allowed roots",
            "local",
            local_git(outside),
            "dev",
            true,
            "outside every directory",
        ),
        (
            "a local folder named through '..'",
            "local",
            folder(
                "app",
                host.0.join("projects/app/../app").display().to_string(),
            ),
            "dev",
            true,
            "not a canonical path",
        ),
        (
            "a local folder on kubernetes",
            "kubernetes",
            folder("app", inside),
            "dev",
            true,
            "local folder",
        ),
    ];
    let catalog = catalogue("debian:trixie-slim");
    for (case, kind, workspace, profile, required, expected) in cases {
        let config = match kind {
            "local" => local(&catalog.0, roots.clone()),
            _ => kubernetes(&catalog.0),
        };

        let problem = assemble(&spec(workspace, profile, required), &config)
            .expect_err(case)
            .to_string();

        assert!(problem.contains(expected), "{case}: {problem}");
    }
    // The implicit default profile may be absent: it is then empty.
    let config = local(&catalog.0, roots);
    let environment = assemble(&spec(TaskWorkspace::none(), "default", false), &config)
        .expect("the empty default profile");
    assert_eq!(environment.profile.version, 0);
}

#[test]
fn a_plain_profile_secret_is_refused_with_the_new_shape() {
    let catalog = TempDir::new();
    catalog.write("profiles/dev.yaml", "version: 1\nsecrets: [github-token]\n");

    let problem = assemble(
        &spec(TaskWorkspace::none(), "dev", true),
        &local(&catalog.0, Vec::new()),
    )
    .unwrap_err()
    .to_string();

    for text in ["github-token", "env:", "file:"] {
        assert!(problem.contains(text), "{text}: {problem}");
    }
}
