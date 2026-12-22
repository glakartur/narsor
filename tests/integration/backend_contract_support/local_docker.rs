//! The contract target of the local adapter in the Docker work mode, on the
//! in-memory Docker ([`FakeDocker`]): no Docker daemon is needed.
//!
//! The fake builds task images in memory and, as a started container, runs
//! the container's program — the [`stub_runner`] mounted at the runner's
//! path in the container — as a host process with the container's
//! arguments and only its environment. So every scenario drives the real
//! container path of the adapter (preflight, the background image build,
//! the per-task record, the `docker run` request, observing and removing by
//! container name) with a runner that speaks the protocol. The read-only
//! runner (D63) stays a host process in this mode, as in production.
//!
//! What the fake cannot prove: that the image builds and the runner starts
//! in a real image, the mounts, the user and the hardening of `docker run`.
//! Unit tests check the `docker` argument lists; the rest is checked by
//! hand against a real daemon (see `docs/dev/building-and-testing.md`).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use super::{stub_runner, ContractTarget};
use narsor_controller::local::backend::{LocalBackend, LocalBackendConfig};
use narsor_controller::local::container::docker::{DockerTransport, UserIds};
use narsor_controller::local::container::docker_fake::FakeDocker;
use narsor_controller::local::container::docker_fake::DAEMON_ID;
use narsor_controller::local::container::image::TaskImages;
use narsor_controller::local::container::secrets::SecretStore;
use narsor_controller::local::container::{ContainerMode, DEFAULT_START_WINDOW, TASK_LABEL};
use narsor_controller::local::paths::{ControllerStatePaths, ControllerWorkPaths};
use narsor_controller_runtime::backend::{ExecutionBackend, TaskResources};
use narsor_engine::domain::{EnvironmentRequest, TaskId, TaskLaunchSpec, TaskWorkspace};

/// The local adapter in the Docker work mode over one shared fake daemon.
pub struct LocalDockerTarget {
    /// The daemon every adapter instance of the target talks to.
    pub docker: Arc<FakeDocker>,
    scratch: PathBuf,
    program: PathBuf,
    /// The id of the published task image in the daemon.
    image: String,
}

impl LocalDockerTarget {
    /// The name of the task's container, while one exists.
    pub fn container_of(&self, task: &TaskResources) -> Option<String> {
        self.docker
            .list_containers(&format!("{TASK_LABEL}={}", task.task_id))
            .into_iter()
            .next()
    }
}

impl ContractTarget for LocalDockerTarget {
    type Backend = LocalBackend;

    fn setup(scratch: &Path) -> Option<Self> {
        let program = stub_runner::install(&scratch.join("bin"));
        let docker = Arc::new(FakeDocker::new());
        docker.run_programs();
        // The image a one-shot build left in the daemon and published.
        let image = docker.add_image("narsor-task-image:contract", BTreeMap::new());
        Some(Self {
            docker,
            scratch: scratch.to_path_buf(),
            program,
            image,
        })
    }

    fn backend(&self) -> LocalBackend {
        // A new instance over the same state directory: exactly a
        // restarted controller.
        let user = current_user();
        let transport: Arc<dyn DockerTransport> = self.docker.clone();
        let state_root = self.scratch.join("state");
        let state = ControllerStatePaths::new(&state_root);
        let mut config = LocalBackendConfig::with_program(
            state.clone(),
            ControllerWorkPaths::new(self.scratch.join("work")),
            &self.program,
        );
        config.docker = Some(transport.clone());
        let catalog = self.scratch.join("catalog");
        fs::create_dir_all(&catalog).unwrap();
        config.environment = Some(crate::environment_support::local_environment(
            &catalog,
            Vec::new(),
        ));
        config.container_mode = Some(ContainerMode {
            images: TaskImages::new(transport, &state, Some(&state_root)),
            secrets: SecretStore::of(&state),
            state_root,
            user,
            host_home: None,
            config_file: None,
            runner_args: Vec::new(),
            automation_secrets: None,
            start_window: DEFAULT_START_WINDOW,
        });
        LocalBackend::new(config)
    }

    /// A new task's spec: the controller assembles its environment, the
    /// published task image pinned in it.
    fn launch_spec(&self) -> TaskLaunchSpec {
        let definition = super::workflow();
        TaskLaunchSpec::for_controller(
            definition.id.clone(),
            definition.version,
            serde_json::json!({}),
            TaskWorkspace::none(),
            EnvironmentRequest {
                default_harness: Some("claude-code".to_string()),
                ..EnvironmentRequest::default()
            },
        )
        .with_definition(&definition)
        .expect("snapshot the definition")
    }

    fn task_image(&self) -> Option<narsor_protocol::controller::TaskImageRecord> {
        let user = current_user();
        Some(
            serde_json::from_value(serde_json::json!({
                "version": 1,
                "image": {"kind": "local", "id": self.image, "daemon_id": DAEMON_ID},
                "user": format!("{}:{}", user.uid, user.gid),
                "base": {"reference": "debian:trixie-slim"},
                "definition_hash": "e".repeat(64),
            }))
            .expect("a record"),
        )
    }

    fn kill_workload(&self, _backend: &LocalBackend, task: &TaskResources) {
        // Someone kills the container from outside (`docker kill`).
        let name = self.container_of(task).expect("a container to kill");
        assert!(self.docker.kill_container(&name), "a container to kill");
    }

    fn storage_dir(&self, backend: &LocalBackend, task: &TaskResources) -> Option<PathBuf> {
        Some(backend.storage_dir(task))
    }

    fn kill_reader(&self, backend: &LocalBackend, task: &TaskResources) -> bool {
        let Some(pid) = backend.reader_pid(task) else {
            return false;
        };
        // SAFETY: signalling the reader's own process group.
        unsafe {
            libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
        }
        true
    }

    fn cleanup(&self, backend: &LocalBackend) {
        self.docker.kill_all_processes();
        // Readers are host processes in this mode too.
        let readers = ControllerWorkPaths::new(self.scratch.join("work")).readers_dir();
        let Ok(entries) = fs::read_dir(readers) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            let key = name.strip_suffix("-reader").unwrap_or(&name).to_string();
            let Ok(task_id) = TaskId::parse(&key) else {
                continue;
            };
            let Ok(task) = backend.resources(&task_id, &key) else {
                continue;
            };
            if let Some(pid) = backend.reader_pid(&task) {
                // SAFETY: as above.
                unsafe {
                    libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
                }
            }
        }
    }

    fn patience(&self) -> Duration {
        Duration::from_secs(30)
    }
}

/// The user the containers run as: the test's own.
fn current_user() -> UserIds {
    // SAFETY: `getuid` and `getgid` take nothing and cannot fail.
    let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
    UserIds { uid, gid }
}
