//! `narsor-cli image build --push`: the task image of `runtime.yaml` is
//! built like the local controller builds it, pushed, and its digest is
//! written back into `runtime.yaml` with every comment kept. Docker is the
//! in-memory fake.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use narsor::cli::commands::{
    image_build_reporting, image_build_with, record_built, ImageBuildArgs,
};
use narsor_docker::docker_fake::{DockerCall, FakeDocker};
use narsor_model::domain::runtime_catalog::{BuiltTaskImage, RuntimeCatalog};

const EXAMPLE: &str = include_str!("../../examples/catalog/runtime/runtime.yaml");

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path =
            std::env::temp_dir().join(format!("narsor-image-build-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn built() -> BuiltTaskImage {
    BuiltTaskImage {
        image: format!(
            "registry.example/team/narsor-task-image@sha256:{}",
            "a".repeat(64)
        ),
        fingerprint: "b".repeat(64),
    }
}

fn parsed(text: &str) -> RuntimeCatalog {
    serde_yaml::from_str(text).expect("runtime.yaml parses")
}

fn comment_lines(text: &str) -> Vec<&str> {
    text.lines()
        .filter(|line| line.trim_start().starts_with('#'))
        .collect()
}

#[test]
fn the_built_record_is_written_and_everything_else_kept() {
    let old_single = "task_image:\n  base: debian:trixie-slim\n  built: { image: \"x@sha256:1\", fingerprint: \"1\" }\n  components: [{ name: a, install: a.sh }]\n";
    let old_block = "# top\ntask_image:\n  base: debian:trixie-slim\n  built:\n    image: old\n    fingerprint: old\n  components: [{ name: a, install: a.sh }] # kept\n";
    for text in [EXAMPLE, old_single, old_block] {
        let written = record_built(text, &built()).expect("recorded");
        for comment in comment_lines(text) {
            assert!(written.contains(comment), "lost comment {comment:?}");
        }
        assert_eq!(written.matches("built:").count(), 1, "{written}");
        let new = parsed(&written);
        assert_eq!(new.task_image.as_ref().unwrap().built, Some(built()));
        let mut old = parsed(text);
        old.task_image.as_mut().unwrap().built = None;
        let mut new = new;
        new.task_image.as_mut().unwrap().built = None;
        assert_eq!(new, old, "{written}");
    }

    let error = record_built("task_image: { base: x }\n", &built()).expect_err("flow mapping");
    assert!(error.contains("built:"), "{error}");
}

/// A catalogue whose `runtime.yaml` is the example's with inline scripts.
fn catalogue(dir: &Path) -> PathBuf {
    let mut text = String::new();
    for line in EXAMPLE.lines() {
        let indent = &line[..line.len() - line.trim_start().len()];
        if line.trim_start().starts_with("install: ") {
            text.push_str(&format!("{indent}install: {{ inline: \"true\" }}\n"));
        } else if line.trim_start().starts_with("version: ") {
            text.push_str(&format!("{indent}version: {{ inline: \"echo 1.2.3\" }}\n"));
        } else {
            text.push_str(line);
            text.push('\n');
        }
    }
    let runtime = dir.join("runtime");
    fs::create_dir_all(&runtime).unwrap();
    let file = runtime.join("runtime.yaml");
    fs::write(&file, text).unwrap();
    file
}

fn args(push: &str) -> ImageBuildArgs {
    ImageBuildArgs {
        push: push.to_string(),
        runtime: None,
        user: "1000:1000".to_string(),
    }
}

#[test]
fn an_image_build_pushes_and_records_the_digest() {
    let temp = TempDir::new();
    let file = catalogue(&temp.0);
    let before = fs::read_to_string(&file).unwrap();
    let docker = Arc::new(FakeDocker::new());
    let dockerfiles = Arc::new(Mutex::new(Vec::new()));
    let seen = dockerfiles.clone();
    docker.on_build(move |request| {
        let file = fs::read_to_string(request.context.join("Dockerfile")).unwrap();
        seen.lock().unwrap().push(file);
    });

    let built = image_build_with(
        docker.as_ref(),
        &temp.0,
        &args("registry.example/team"),
        &temp.0,
    )
    .expect("built and pushed");

    let calls = docker.calls();
    let builds: Vec<_> = calls
        .iter()
        .filter_map(|call| match call {
            DockerCall::BuildImage(request) => Some(request.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(builds.len(), 1);
    assert!(builds[0].build_args.contains(&(
        "NARSOR_CLAUDE_CODE_VERSION".to_string(),
        "1.2.3".to_string()
    )));
    assert!(
        dockerfiles.lock().unwrap()[0].contains(":1000:1000:"),
        "uid 1000"
    );
    let pushes: Vec<_> = calls
        .iter()
        .filter_map(|call| match call {
            DockerCall::Push(tag) => Some(tag.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(pushes.len(), 1);
    assert!(
        pushes[0].starts_with("registry.example/team/narsor-task-image:"),
        "{pushes:?}"
    );

    let after = fs::read_to_string(&file).unwrap();
    let runtime = parsed(&after);
    let task_image = runtime.task_image.expect("task_image");
    let recorded = task_image.built.clone().expect("built");
    assert_eq!(recorded, built);
    assert!(recorded
        .image
        .starts_with("registry.example/team/narsor-task-image@sha256:"));
    assert_eq!(recorded.fingerprint, task_image.fingerprint());
    for comment in comment_lines(&before) {
        assert!(after.contains(comment), "lost comment {comment:?}");
    }
    assert!(
        !temp.0.read_dir().unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("narsor-image-build-")
        }),
        "the build context is removed"
    );
}

#[test]
fn a_failed_push_names_the_registry_and_leaves_runtime_yaml_alone() {
    let temp = TempDir::new();
    let file = catalogue(&temp.0);
    let before = fs::read(&file).unwrap();
    let docker = FakeDocker::new();
    docker.fail_pushes(Some("denied: requested access to the resource is denied"));

    let error = image_build_with(&docker, &temp.0, &args("registry.example/team"), &temp.0)
        .expect_err("the push fails");

    assert_eq!(error.exit_code, 1);
    assert!(
        error.message.contains("registry.example/team"),
        "{}",
        error.message
    );
    assert!(error.message.contains("docker login"), "{}", error.message);
    assert_eq!(fs::read(&file).unwrap(), before);
}

/// `narsor-cli image build` finds `{catalog}/runtime/runtime.yaml` through
/// the CLI's own configuration: `server.catalog` is resolved for it.
#[tokio::test]
async fn the_command_reads_the_catalogue_of_the_cli_configuration() {
    use clap::Parser as _;

    let temp = TempDir::new();
    let catalog = temp.0.join("catalog");
    fs::create_dir_all(&catalog).unwrap();
    let file = temp.0.join("config.yaml");
    fs::write(
        &file,
        format!("server:\n  catalog: {}\n", catalog.display()),
    )
    .unwrap();
    let flags = narsor::config::Flags {
        root: None,
        config: Some(file.clone()),
    };
    let resolved = narsor::config::resolve(&flags, &Default::default(), narsor::config::Scope::CLI);
    let cli = narsor::cli::Cli::parse_from([
        "narsor-cli",
        "--config",
        file.to_str().unwrap(),
        "image",
        "build",
        "--push",
        "registry.example/team",
    ]);

    let code = narsor::cli::run(cli, resolved).await;

    assert_eq!(
        code, 2,
        "a usage error: the catalogue has no runtime/runtime.yaml"
    );
}

#[test]
fn a_failing_version_script_is_reported_and_the_build_goes_on() {
    let temp = TempDir::new();
    let file = catalogue(&temp.0);
    let text = fs::read_to_string(&file)
        .unwrap()
        .replacen("echo 1.2.3", "exit 3", 1);
    fs::write(&file, text).unwrap();
    let docker = FakeDocker::new();
    let mut warnings = Vec::new();

    image_build_reporting(
        &docker,
        &temp.0,
        &args("registry.example/team"),
        &temp.0,
        &mut warnings,
    )
    .expect("the build goes on");

    let warnings = String::from_utf8(warnings).unwrap();
    assert!(warnings.contains("component 'claude-code'"), "{warnings}");
    assert!(warnings.contains("empty version"), "{warnings}");
}
