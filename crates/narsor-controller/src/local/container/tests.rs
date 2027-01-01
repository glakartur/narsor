use std::ffi::OsString;
use std::io;
use std::sync::Mutex;
use std::time::Instant;

use super::*;
use crate::local::backend::LocalBackend;
use crate::local::paths::{ControllerStatePaths, ControllerWorkPaths};
use crate::local::process::process_alive;
use crate::local::test_support::Scratch;
use crate::local::workload::LastRunner;
use narsor_controller_runtime::backend::{ExecutionBackend, Removal, StorageState};
use narsor_model::domain::TaskId;

/// KTD8: the image label of a controller is its `controller-id` file. A
/// controller without one gets the label computed from its canonical
/// directory (what the label always was), written down once; a recorded id
/// is kept even when it differs, so a moved controller keeps its images.
#[test]
fn the_controller_id_is_initialised_from_the_controller_directory_and_then_kept() {
    use sha2::{Digest as _, Sha256};
    let scratch = Scratch::new();
    let state = scratch.backend.config.state.clone();

    let id = image::controller_id(&state);

    let canonical = fs::canonicalize(state.dir()).unwrap();
    let hash: String = Sha256::digest(canonical.as_os_str().as_encoded_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_eq!(id, hash[..16]);
    assert_eq!(
        fs::read_to_string(state.controller_id_file())
            .unwrap()
            .trim(),
        id
    );

    fs::write(state.controller_id_file(), "0123456789abcdef\n").unwrap();
    assert_eq!(image::controller_id(&state), "0123456789abcdef");
}

/// KTD7: a container gets the pass-through variables, the configured
/// ones and the mark; nothing else of the controller's environment.
#[test]
fn a_containers_environment_is_exactly_the_allowlist() {
    let process: Vec<(OsString, OsString)> = [
        ("PATH", "/usr/bin"),
        ("HOME", "/home/me"),
        ("USER", "me"),
        ("XDG_CONFIG_HOME", "/home/me/.config"),
        ("NARSOR_ENROLLMENT_CODE", "secret"),
        ("ANTHROPIC_API_KEY", "sk-ant"),
        ("CLAUDE_CODE_OAUTH_TOKEN", "token"),
        ("SSH_AUTH_SOCK", "/run/ssh"),
        ("TERM", "xterm"),
        ("LANG", "pl_PL.UTF-8"),
        ("LC_ALL", "C"),
        ("TZ", "Europe/Warsaw"),
        ("https_proxy", "http://proxy:3128"),
        ("NO_PROXY", "localhost"),
    ]
    .into_iter()
    .map(|(name, value)| (name.into(), value.into()))
    .collect();
    let configured = vec![("RUST_LOG".into(), "debug".into())];

    let env = container_env(process, &configured, "narsor-local-1");

    let names: Vec<&str> = env.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(
        names,
        [
            "TERM",
            "LANG",
            "LC_ALL",
            "TZ",
            "https_proxy",
            "NO_PROXY",
            "RUST_LOG",
            WORKLOAD_MARK_ENV
        ]
    );
    assert_eq!(env.last().unwrap().1, "narsor-local-1");
}

#[test]
fn only_a_loader_failure_reads_as_a_runner_that_cannot_run_in_the_image() {
    let cases = [
        (
            "/opt/narsor/bin/narsor-runner: /lib/x86_64-linux-gnu/libc.so.6: version \
             `GLIBC_2.39' not found (required by /opt/narsor/bin/narsor-runner)",
            true,
        ),
        (
            "[FATAL tini (7)] exec /opt/narsor/bin/narsor-runner failed: No such file or \
             directory",
            true,
        ),
        (
            "exec /opt/narsor/bin/narsor-runner: exec format error",
            true,
        ),
        (
            "runner failed: cannot read /x/credential: No such file or directory",
            false,
        ),
        (
            "runner problem (secret): 'gitlab-token' is not mounted",
            false,
        ),
    ];
    for (logs, expected) in cases {
        let problem = loader_problem(
            &format!("starting\n{logs}\n"),
            "runner",
            RUNNER_IN_CONTAINER,
        );
        assert_eq!(problem.is_some(), expected, "{logs}");
        if let Some(problem) = problem {
            assert!(problem.contains("glibc 2.39"), "{problem}");
        }
    }
}

/// The Docker work mode against the in-memory Docker.
mod containers {
    use crate::local::backend::LocalBackendConfig;
    use narsor_controller_runtime::backend::{
        RunnerCredential, WorkerInstance, WorkerLaunch, WorkerPhase, WorkerSpec,
    };
    use narsor_controller_runtime::component_start::{ComponentCopy, LaunchStart};
    use std::collections::HashMap;
    use std::sync::mpsc;

    use super::*;
    use crate::local::container::docker_fake::{DockerCall, FakeDocker};
    use crate::local::container::image::{
        definition_hash, PullSchedule, TaskImages, BUILT_AT_LABEL, DEFINITION_LABEL,
    };
    use narsor_docker::task_image::INSTANCE_LABEL;
    use narsor_model::domain::{
        ComponentSecret, ImageDigest, ImageSource, ImageSpec, PinnedImageComponent,
        ResolvedEnvironment, ResolvedImage, ResourceProfile, SecretDelivery, SecretReference,
        TaskImageComponent, TaskRepository, TaskWorkspace,
    };
    use narsor_protocol::controller::{InstanceId, KeptImages, RuntimeKey};

    const USER: UserIds = UserIds {
        uid: 1000,
        gid: 100,
    };

    /// A scratch backend in the Docker mode over a fake Docker, with a
    /// approved task image in the daemon (as the build of an approval left it),
    /// a local workspace, a configuration file and a token
    /// store.
    struct Fixture {
        scratch: Scratch,
        docker: Arc<FakeDocker>,
        /// The id of the published local image.
        published: String,
        /// When a failed pull runs again; read by [`Fixture::backend`].
        schedule: PullSchedule,
    }

    /// A pull schedule short enough for tests: a registry window of half a
    /// second.
    const TEST_SCHEDULE: PullSchedule = PullSchedule {
        daemon_delay: Duration::from_millis(50),
        first_delay: Duration::from_millis(20),
        max_delay: Duration::from_millis(80),
        window: Duration::from_millis(500),
    };

    impl Fixture {
        fn new() -> Self {
            let scratch = Scratch::new();
            fs::create_dir_all(scratch.root.join("project")).unwrap();
            fs::write(scratch.root.join("config.yaml"), "{}\n").unwrap();
            let docker = Arc::new(FakeDocker::new());
            let published = docker.add_image(
                "narsor-task-image:published",
                BTreeMap::from([
                    (MANAGED_LABEL.to_string(), "true".to_string()),
                    (
                        BUILT_AT_LABEL.to_string(),
                        "2020-01-01T00:00:00Z".to_string(),
                    ),
                ]),
            );
            let mut fixture = Self {
                scratch,
                docker,
                published,
                schedule: TEST_SCHEDULE,
            };
            fixture.use_backend(true);
            fixture
        }

        fn root(&self) -> &Path {
            &self.scratch.root
        }

        /// The controller's state, below the state root `<root>/state`.
        fn state(&self) -> ControllerStatePaths {
            self.scratch.backend.config.state.clone()
        }

        fn store(&self) -> SecretStore {
            SecretStore::of(&self.state())
        }

        /// A backend over the same root: in the Docker mode, or in the
        /// process mode with the transport.
        fn backend(&self, docker_mode: bool) -> LocalBackend {
            let mut config = (*self.scratch.backend.config).clone();
            config.docker = Some(self.docker.clone());
            config.container_mode = docker_mode.then(|| ContainerMode {
                images: TaskImages::with_schedule(
                    self.docker.clone(),
                    &self.state(),
                    self.schedule,
                ),
                secrets: self.store(),
                state_root: self.root().join("state"),
                user: USER,
                config_file: Some(self.root().join("config.yaml")),
                runner_args: Vec::new(),
                automation_secrets: Some(self.root().join("automation-secrets")),
                start_window: DEFAULT_START_WINDOW,
            });
            LocalBackend::new(config)
        }

        /// The Docker mode's backend with its configuration changed.
        fn backend_with(&self, change: impl FnOnce(&mut LocalBackendConfig)) -> LocalBackend {
            let mut config = (*self.backend(true).config).clone();
            change(&mut config);
            LocalBackend::new(config)
        }

        fn use_backend(&mut self, docker_mode: bool) {
            self.scratch.backend = self.backend(docker_mode);
        }

        fn backend_ref(&self) -> &LocalBackend {
            &self.scratch.backend
        }

        fn task(&self, key: &str) -> TaskResources {
            let id = TaskId::parse(key).unwrap();
            self.backend_ref().resources(&id, key).unwrap()
        }

        /// A sealed definition of an older version (KTD5).
        fn sealed_image(&self) -> TaskImage {
            TaskImage {
                base: ImageSpec::pinned("debian:trixie-slim"),
                components: vec![TaskImageComponent {
                    name: "claude-code".into(),
                    install: Some("echo claude\n".into()),
                    version: None,
                    secrets: vec![ComponentSecret {
                        name: "claude-token".into(),
                        delivery: SecretDelivery::Env("CLAUDE_CODE_OAUTH_TOKEN".into()),
                    }],
                }],
                secrets: Vec::new(),
            }
        }

        /// An environment that pins the published image `pinned` with the
        /// component `claude-code` and its secret.
        fn pinning(&self, pinned: &str, digest: &str) -> ResolvedEnvironment {
            let mut environment = ResolvedEnvironment::harness_only("claude-code");
            environment.base_image = Some(ResolvedImage {
                reference: pinned.to_string(),
                digest: ImageDigest::parse(digest).unwrap(),
                pinned: pinned.to_string(),
                source: ImageSource::PublishedTaskImage,
            });
            environment.secrets = vec![SecretReference::new(
                "claude-token",
                "claude-code",
                "claude-token",
                SecretDelivery::Env("CLAUDE_CODE_OAUTH_TOKEN".into()),
            )];
            environment.with_image_components(vec![PinnedImageComponent {
                name: "claude-code".into(),
                version: Some("2.0.1".into()),
            }])
        }

        fn environment(&self) -> ResolvedEnvironment {
            self.pinning(&self.published, &self.published)
        }

        fn launch(&self, key: &str, environment: ResolvedEnvironment) -> WorkloadLaunch {
            self.launch_from(key, environment, &self.root().join("project"))
        }

        /// A launch whose local workspace source is `project`.
        fn launch_from(
            &self,
            key: &str,
            environment: ResolvedEnvironment,
            project: &Path,
        ) -> WorkloadLaunch {
            let workspace = TaskWorkspace::single(TaskRepository::new(
                "project",
                TaskRepositorySource::Local {
                    path: project.display().to_string(),
                },
            ));
            let spec = TaskLaunchSpec::new(
                "wf",
                1,
                serde_json::json!({}),
                workspace,
                environment,
                ResourceProfile::new(1000, 2048),
            );
            WorkloadLaunch {
                task_id: TaskId::parse(key).unwrap(),
                generation: 1,
                incarnation: format!("{key}-g1"),
                lease_epoch: 1,
                launch_spec: serde_json::to_value(spec).unwrap(),
                control_plane_url: "http://127.0.0.1:9".into(),
                credential: narsor_controller_runtime::backend::RunnerCredential::new("nsr.test"),
                egress_reporter: None,
                start: LaunchStart::default(),
            }
        }

        fn default_launch(&self, key: &str) -> WorkloadLaunch {
            self.launch(key, self.environment())
        }

        /// Observes until the workload leaves `Starting`, issuing the fresh
        /// credential its start asks for as the controller would.
        async fn settled(&self, task: &TaskResources) -> Option<WorkloadState> {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let observed = self.backend_ref().observe(task).await.unwrap().workload;
                self.issue_wanted_credential(task, FRESH_CREDENTIAL);
                match &observed {
                    Some(state) if state.phase == WorkloadPhase::Starting => {
                        assert!(Instant::now() < deadline, "still starting");
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    _ => return observed,
                }
            }
        }

        /// Hands the backend `credential` when it asked for one of `task`.
        fn issue_wanted_credential(&self, task: &TaskResources, credential: &str) {
            let specs = self.backend_ref().launch_specs().expect("shared");
            for generation in 1..=2 {
                if let Some(incarnation) = specs.credential_request(&task.task_id, generation) {
                    specs.provide_credential(
                        &task.task_id,
                        generation,
                        &incarnation,
                        narsor_controller_runtime::backend::RunnerCredential::new(credential),
                    );
                }
            }
        }

        /// Provisions the task and waits for its running container.
        async fn running(&self, key: &str) -> (TaskResources, RunRequest) {
            let task = self.task(key);
            self.backend_ref()
                .provision(&task, &self.default_launch(key))
                .await
                .unwrap();
            let state = self.settled(&task).await.unwrap();
            assert_eq!(state.phase, WorkloadPhase::Running);
            let run = self
                .docker
                .runs()
                .into_iter()
                .rev()
                .find(|run| run.labels[TASK_LABEL] == key)
                .expect("a container ran");
            (task, run)
        }

        fn task_record(&self, task: &TaskResources) -> Option<TaskRecord> {
            self.backend_ref().store.read_task_record(task)
        }
    }

    /// The credential the test's "controller" issues when a container
    /// starts.
    const FRESH_CREDENTIAL: &str = "nsr.fresh";

    fn arg_after<'a>(run: &'a RunRequest, flag: &str) -> Vec<&'a str> {
        run.args
            .windows(2)
            .filter(|pair| pair[0] == flag)
            .map(|pair| pair[1].as_str())
            .collect()
    }

    /// KTD6: every path the runner is told about is inside a mount.
    fn assert_paths_mounted(run: &RunRequest) {
        let mounted = |path: &Path| {
            run.mounts
                .iter()
                .any(|mount| path.starts_with(&mount.target))
        };
        assert!(mounted(Path::new(&run.program)), "the runner binary");
        assert!(mounted(run.workdir.as_deref().unwrap()), "the workdir");
        for arg in run.args.iter().filter(|arg| arg.starts_with('/')) {
            assert!(mounted(Path::new(arg)), "{arg} is not mounted");
        }
    }

    /// The last automation worker that ran.
    fn worker_run(fixture: &Fixture) -> Option<RunRequest> {
        fixture
            .docker
            .runs()
            .into_iter()
            .rfind(|run| run.program.ends_with("narsor-observer-worker"))
    }

    /// The published image of the automations.
    fn worker_spec(fixture: &Fixture) -> WorkerSpec {
        WorkerSpec {
            image: fixture.published.clone(),
            reference: fixture.published.clone(),
            secrets: vec!["gitlab-token=env:GITLAB_TOKEN".parse().unwrap()],
            start: Vec::new(),
            version: None,
            identity: "sha256:definition".into(),
            visible_secrets: None,
        }
    }

    /// The owner's automation runtime.
    fn owner() -> RuntimeKey {
        RuntimeKey::owner(RuntimeKind::Automation)
    }

    /// What the controller sees of the owner's worker.
    async fn owner_worker(backend: &LocalBackend) -> Option<WorkerInstance> {
        backend
            .observe_automation_workers()
            .await
            .unwrap()
            .remove(&owner())
    }

    fn worker_launch(fixture: &Fixture, incarnation: &str) -> WorkerLaunch {
        WorkerLaunch {
            incarnation: incarnation.into(),
            worker: worker_spec(fixture),
            components: Vec::new(),
            control_plane_url: "http://127.0.0.1:4100".into(),
            credential: RunnerCredential::new("nsw.worker-secret"),
        }
    }

    /// The server's secrets directory, holding `secrets`.
    fn automation_secrets(fixture: &Fixture, secrets: &[(&str, &str)]) {
        let dir = fixture.root().join("automation-secrets");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        for (name, value) in secrets {
            fs::write(dir.join(name), value).unwrap();
        }
    }

    #[tokio::test]
    async fn only_the_automation_worker_gets_the_automations_secrets_and_its_credential() {
        let fixture = Fixture::new();
        fixture.store().set("claude-token", "oauth-secret").unwrap();
        automation_secrets(&fixture, &[("jira-token", "jira-1"), (".hidden", "no")]);
        let backend = fixture.backend_ref();
        assert!(backend.runs_automation_worker());

        backend
            .create_automation_worker(&owner(), &worker_launch(&fixture, "worker-1"))
            .await
            .unwrap();

        let seen = owner_worker(backend).await.unwrap();
        assert_eq!(seen.incarnation, "worker-1");
        assert_eq!(seen.image, fixture.published);
        assert_eq!(seen.phase, WorkerPhase::Running);
        let worker = worker_run(&fixture).expect("the worker's container");
        assert_eq!(worker.image, fixture.published);
        assert_eq!(arg_after(&worker, "--server"), ["http://127.0.0.1:4100"]);
        let programs: Vec<_> = worker
            .mounts
            .iter()
            .filter(|mount| mount.target.starts_with("/opt/narsor/bin"))
            .collect();
        let sources: Vec<_> = programs.iter().map(|mount| mount.source.clone()).collect();
        assert_eq!(
            sources,
            [
                fixture.root().join("narsor-observer-worker"),
                fixture.root().join("narsor-cli")
            ],
            "both programs are the host's"
        );
        assert!(programs.iter().all(|mount| mount.read_only));
        assert_eq!(
            arg_after(&worker, "--deliver-secret"),
            ["gitlab-token=env:GITLAB_TOKEN"]
        );
        let given = worker
            .mounts
            .iter()
            .find(|mount| {
                mount.target.join("credential")
                    == Path::new(arg_after(&worker, "--credential-file")[0])
            })
            .expect("the credential's mount")
            .source
            .clone();
        assert_eq!(
            fs::read_to_string(given.join("credential")).unwrap(),
            "nsw.worker-secret"
        );
        let copied = || -> BTreeMap<String, String> {
            fs::read_dir(given.join("secrets"))
                .unwrap()
                .map(|entry| entry.unwrap())
                .map(|entry| {
                    (
                        entry.file_name().into_string().unwrap(),
                        fs::read_to_string(entry.path()).unwrap(),
                    )
                })
                .collect()
        };
        assert_eq!(
            copied(),
            BTreeMap::from([("jira-token".into(), "jira-1".into())]),
            "no task secret, nothing hidden"
        );

        // A task's container mounts nothing of it.
        let (_, task) = fixture.running("task-1").await;
        for mount in &task.mounts {
            assert!(
                !given.starts_with(&mount.source) && !mount.source.starts_with(&given),
                "{mount:?}"
            );
        }

        // Changed secrets reach the running worker.
        automation_secrets(
            &fixture,
            &[("jira-token", "jira-2"), ("git-token", "git-1")],
        );
        backend.observe_automation_workers().await.unwrap();
        assert_eq!(
            copied(),
            BTreeMap::from([
                ("git-token".into(), "git-1".into()),
                ("jira-token".into(), "jira-2".into()),
            ])
        );

        // A secret taken away leaves, whatever else is wrong there.
        automation_secrets(&fixture, &[("git-token", "git-1")]);
        std::os::unix::fs::symlink(
            "nowhere",
            fixture.root().join("automation-secrets/dangling"),
        )
        .unwrap();
        backend.observe_automation_workers().await.unwrap();
        assert_eq!(
            copied(),
            BTreeMap::from([("git-token".into(), "git-1".into())])
        );

        // Its credential and secrets go with it.
        assert!(backend
            .remove_automation_worker(&owner())
            .await
            .unwrap()
            .is_complete());
        assert!(backend
            .observe_automation_workers()
            .await
            .unwrap()
            .is_empty());
        assert!(!given.exists());
    }

    /// The secrets in the copy that the worker of `run` mounts.
    fn copied_secrets(run: &RunRequest) -> BTreeMap<String, String> {
        let credential = Path::new(arg_after(run, "--credential-file")[0]);
        let mount = run
            .mounts
            .iter()
            .find(|mount| mount.target.join("credential") == credential)
            .expect("the credential's mount");
        fs::read_dir(mount.source.join("secrets"))
            .unwrap()
            .map(|entry| entry.unwrap())
            .map(|entry| {
                (
                    entry.file_name().into_string().unwrap(),
                    fs::read_to_string(entry.path()).unwrap(),
                )
            })
            .collect()
    }

    /// A set's worker is a container of its own beside the owner's, and sees
    /// only the secrets of its runtime, also after they change.
    #[tokio::test]
    async fn a_set_worker_runs_beside_the_owners_with_only_the_secrets_of_its_runtime() {
        let mut fixture = Fixture::new();
        automation_secrets(&fixture, &[("owner-token", "o-1"), ("team-token", "t-1")]);
        let backend = fixture.backend_ref();
        let team = RuntimeKey::of_set("team", RuntimeKind::Automation);
        let mut of_team = worker_launch(&fixture, "team-1");
        of_team.worker.visible_secrets = Some(BTreeSet::from(["team-token".into()]));
        let mut of_owner = worker_launch(&fixture, "owner-1");
        of_owner.worker.visible_secrets = Some(BTreeSet::from(["owner-token".into()]));

        backend
            .create_automation_worker(&owner(), &of_owner)
            .await
            .unwrap();
        let owner_run = worker_run(&fixture).unwrap();
        backend
            .create_automation_worker(&team, &of_team)
            .await
            .unwrap();
        let team_run = worker_run(&fixture).unwrap();

        assert_ne!(owner_run.name, team_run.name);
        assert!(team_run.name.ends_with("-set-team-w"), "{}", team_run.name);
        let incarnations =
            |seen: BTreeMap<RuntimeKey, WorkerInstance>| -> Vec<(RuntimeKey, String)> {
                seen.into_iter()
                    .map(|(key, worker)| (key, worker.incarnation))
                    .collect()
            };
        let both = backend.observe_automation_workers().await.unwrap();
        assert_eq!(
            incarnations(both),
            [(owner(), "owner-1".into()), (team.clone(), "team-1".into())]
        );
        assert_eq!(
            copied_secrets(&team_run),
            BTreeMap::from([("team-token".into(), "t-1".into())])
        );
        assert_eq!(
            copied_secrets(&owner_run),
            BTreeMap::from([("owner-token".into(), "o-1".into())])
        );

        // Also a new process of the controller keeps the copy to the list.
        automation_secrets(&fixture, &[("owner-token", "o-2"), ("team-token", "t-2")]);
        fixture.use_backend(true);
        let backend = fixture.backend_ref();
        backend.observe_automation_workers().await.unwrap();
        assert_eq!(
            copied_secrets(&team_run),
            BTreeMap::from([("team-token".into(), "t-2".into())])
        );

        backend.remove_automation_worker(&team).await.unwrap();
        let left = backend.observe_automation_workers().await.unwrap();
        assert_eq!(incarnations(left), [(owner(), "owner-1".into())]);
    }

    /// A component with a `start` script, `AGENTS.md` with the text `agents`
    /// and an executable file in a folder.
    fn component(name: &str, agents: &str) -> ComponentCopy {
        use sha2::{Digest as _, Sha256};
        let digest = |bytes: &[u8]| -> String {
            Sha256::digest(bytes)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect()
        };
        let script = "cp -r \"$NARSOR_COMPONENT_FILES/.\" \"$HOME/\"";
        let tool = "#!/bin/sh\necho tool";
        let content: HashMap<String, Arc<[u8]>> = [agents, tool, script]
            .map(|text| (digest(text.as_bytes()), text.as_bytes().into()))
            .into();
        let manifest = serde_json::from_value(serde_json::json!({
            "component": name,
            "script": digest(script.as_bytes()),
            "files": {
                "AGENTS.md": { "sha256": digest(agents.as_bytes()), "executable": false },
                "bin/tool": { "sha256": digest(tool.as_bytes()), "executable": true },
            },
        }))
        .unwrap();
        ComponentCopy::new(manifest, &content).unwrap()
    }

    /// The host directories of the components that `run` mounts, in the order
    /// of its `--component-start` arguments.
    fn component_mounts(run: &RunRequest) -> Vec<PathBuf> {
        arg_after(run, "--component-start")
            .into_iter()
            .map(|target| {
                let mount = run
                    .mounts
                    .iter()
                    .find(|mount| mount.target == Path::new(target))
                    .expect("a mount of its own");
                assert!(mount.read_only, "{mount:?}");
                mount.source.clone()
            })
            .collect()
    }

    /// The components of a start wait with the container for its image, also
    /// over a restart of the controller, and their copies stay after the task
    /// that used them.
    #[tokio::test]
    async fn a_task_gets_the_components_of_its_start_and_their_copies_outlive_it() {
        let mut fixture = Fixture::new();
        fixture.store().set("claude-token", "t").unwrap();
        let (first, second) = (component("zeta", "one"), component("alpha", "one"));
        let active = [first.clone(), second.clone()];
        let mut launch = fixture.default_launch("task-1");
        launch.start = LaunchStart {
            version: None,
            components: active.to_vec(),
            image_outdated: true,
        };
        let task = fixture.task("task-1");
        fixture
            .backend_ref()
            .provision(&task, &launch)
            .await
            .unwrap();
        // A new controller process: the active version has other components
        // meanwhile, and it fetched the launch spec again.
        fixture.use_backend(true);
        let backend = fixture.backend_ref();
        backend
            .launch_specs()
            .unwrap()
            .insert(&task.task_id, 1, launch.launch_spec.clone());
        backend.keep_component_copies(&[]).await.unwrap();

        fixture.settled(&task).await.unwrap();

        let run = fixture.docker.runs().pop().expect("a container ran");
        assert_paths_mounted(&run);
        assert!(run.args.contains(&"--image-outdated".to_string()));
        let copies = component_mounts(&run);
        let names: Vec<String> = copies
            .iter()
            .map(|copy| {
                let text = fs::read(copy.join("component.json")).unwrap();
                serde_json::from_slice::<serde_json::Value>(&text).unwrap()["component"]
                    .as_str()
                    .unwrap()
                    .to_string()
            })
            .collect();
        assert_eq!(names, ["zeta", "alpha"], "in the order of the runtime");
        // What the runner does with the mounts before the work.
        let (home, work_dir) = (fixture.root().join("home"), fixture.root().join("scripts"));
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&work_dir).unwrap();
        narsor_shared::component_start::StartScripts {
            mounts: copies.clone(),
            home: home.clone(),
            work_dir,
            path: std::env::var("PATH").unwrap(),
            masker: Default::default(),
            remedy: String::new(),
            time_limit: Duration::from_secs(20),
        }
        .run()
        .unwrap();
        assert_eq!(fs::read_to_string(home.join("AGENTS.md")).unwrap(), "one");
        let ran = std::process::Command::new(home.join("bin/tool")).output();
        assert_eq!(ran.unwrap().stdout, b"tool\n");

        backend.archive(&task).await.unwrap();
        backend.keep_component_copies(&active).await.unwrap();
        assert!(copies.iter().all(|copy| copy.is_dir()), "still active");
        backend.keep_component_copies(&[second]).await.unwrap();
        assert!(!copies[0].exists() && copies[1].is_dir());
    }

    /// After an activation without the files, the copy goes away with the last
    /// container that uses it.
    #[tokio::test]
    async fn an_inactive_copy_stays_while_the_automation_worker_or_a_task_uses_it() {
        let fixture = Fixture::new();
        fixture.store().set("claude-token", "t").unwrap();
        automation_secrets(&fixture, &[]);
        let backend = fixture.backend_ref();
        let (of_task, of_worker) = (component("lint", "task"), component("glab", "worker"));
        let task = fixture.task("task-1");
        let mut launch = fixture.default_launch("task-1");
        launch.start.components = vec![of_task];
        backend.provision(&task, &launch).await.unwrap();
        fixture.settled(&task).await.unwrap();
        let task_copy = component_mounts(&fixture.docker.runs()[0])[0].clone();
        let mut worker = worker_launch(&fixture, "worker-1");
        worker.components = vec![of_worker];
        backend
            .create_automation_worker(&owner(), &worker)
            .await
            .unwrap();
        let run = worker_run(&fixture).unwrap();
        let worker_copy = component_mounts(&run)[0].clone();

        backend.keep_component_copies(&[]).await.unwrap();
        assert!(task_copy.is_dir() && worker_copy.is_dir(), "both in use");

        backend.release_compute(&task).await.unwrap();
        backend.keep_component_copies(&[]).await.unwrap();
        assert!(!task_copy.exists() && worker_copy.is_dir());

        backend.remove_automation_worker(&owner()).await.unwrap();
        backend.keep_component_copies(&[]).await.unwrap();
        assert!(!worker_copy.exists());
    }

    #[tokio::test]
    async fn a_worker_without_narsor_cli_on_the_host_is_refused_with_the_file_and_the_fix() {
        let fixture = Fixture::new();
        let cli = fixture.root().join("narsor-cli");
        fs::remove_file(&cli).unwrap();

        let refused = fixture
            .backend_ref()
            .prepare_automation_worker(&owner(), &worker_launch(&fixture, "worker-1").worker)
            .await
            .unwrap_err()
            .to_string();

        assert!(
            refused.contains(&cli.display().to_string()) && refused.contains("install"),
            "{refused}"
        );
        assert!(worker_run(&fixture).is_none());
    }

    #[tokio::test]
    async fn a_worker_that_cannot_start_names_the_step_of_its_own_runtime() {
        let fixture = Fixture::new();
        let gone = WorkerSpec {
            image: format!("sha256:{}", "0".repeat(64)),
            ..worker_spec(&fixture)
        };
        let without_directory = fixture.backend_with(|config| {
            config.container_mode.as_mut().unwrap().automation_secrets = None;
        });
        let present = worker_spec(&fixture);
        let without_secrets = WorkerSpec {
            secrets: Vec::new(),
            ..present.clone()
        };

        let missing_image = fixture
            .backend_ref()
            .prepare_automation_worker(&owner(), &gone)
            .await;
        let no_directory = without_directory
            .prepare_automation_worker(&owner(), &present)
            .await;

        for (refused, step) in [
            (missing_image, "narsor-cli catalog approve"),
            (no_directory, "--automation-secrets-dir <directory>"),
        ] {
            let refused = refused.unwrap_err().to_string();
            assert!(refused.contains(step), "{refused}");
            assert!(!refused.contains("refresh-env"), "{refused}");
        }
        without_directory
            .prepare_automation_worker(&owner(), &without_secrets)
            .await
            .expect("needs no directory");
    }

    #[tokio::test]
    async fn a_process_mode_controller_removes_the_worker_the_docker_mode_left() {
        let mut fixture = Fixture::new();
        automation_secrets(&fixture, &[("jira-token", "jira-1")]);
        fixture
            .backend_ref()
            .create_automation_worker(&owner(), &worker_launch(&fixture, "left-behind"))
            .await
            .unwrap();
        fixture.use_backend(false);
        let backend = fixture.backend_ref();
        assert!(!backend.runs_automation_worker());

        let left = owner_worker(backend).await;
        assert_eq!(left.unwrap().incarnation, "left-behind");
        backend.remove_automation_worker(&owner()).await.unwrap();

        assert!(!fixture.state().automation_worker_dir().exists());
        // Later it asks Docker, which may be gone, nothing.
        fixture.docker.set_unreachable(true);
        assert!(backend
            .observe_automation_workers()
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn a_worker_left_by_a_killed_controller_is_found_again_and_one_that_ended_says_why() {
        let mut fixture = Fixture::new();
        automation_secrets(&fixture, &[]);
        fixture
            .backend_ref()
            .create_automation_worker(&owner(), &worker_launch(&fixture, "left-behind"))
            .await
            .unwrap();
        let name = worker_run(&fixture).unwrap().name;
        for (code, logs, expected) in [
            (
                1,
                "/opt/narsor/bin/narsor-observer-worker: version `GLIBC_2.39' not found",
                "glibc 2.39",
            ),
            (3, "Error: refused", "credential"),
            (
                101,
                "No CA certificates were loaded\nnote: run with `RUST_BACKTRACE=1`\n",
                "No CA certificates",
            ),
        ] {
            // A new controller process over the same state.
            fixture.use_backend(true);
            fixture
                .docker
                .set_container_state(&name, ContainerState::Exited(code));
            fixture.docker.set_container_logs(&name, logs);

            let seen = owner_worker(fixture.backend_ref()).await.unwrap();

            assert_eq!(seen.incarnation, "left-behind");
            let WorkerPhase::Ended { problem } = seen.phase else {
                panic!("{:?}", seen.phase);
            };
            assert!(problem.contains(expected), "{problem}");
        }
    }

    /// KTD4, KTD12: the container starts on the published image its
    /// environment pins, without any build.
    #[tokio::test]
    async fn a_container_starts_on_the_pinned_published_image_with_only_what_the_task_needs() {
        let fixture = Fixture::new();
        fixture.store().set("claude-token", "oauth-secret").unwrap();
        fixture.store().set("db-password", "db-secret").unwrap();
        let mut environment = fixture.environment();
        environment.secrets.push(SecretReference::new(
            "db-password",
            "task-image",
            "db-password",
            SecretDelivery::Env("DATABASE_PASSWORD".into()),
        ));
        let launch = fixture.launch("task-1", environment);
        let task = fixture.task("task-1");

        let provisioned = fixture
            .backend_ref()
            .provision(&task, &launch)
            .await
            .unwrap();

        assert_eq!(provisioned.workload.phase, WorkloadPhase::Starting);
        let state = fixture.settled(&task).await.unwrap();
        assert_eq!(state.phase, WorkloadPhase::Running);
        let runs = fixture.docker.runs();
        assert_eq!(runs.len(), 1);
        let run = &runs[0];
        assert!(fixture.docker.builds().is_empty(), "nothing is built");

        // The published image, the workload's name and labels, the host
        // user (the hardening flags are fixed by the transport).
        assert_eq!(run.image, fixture.published);
        assert_eq!(run.name, state.uid);
        assert_eq!(run.labels[WORKLOAD_LABEL], state.uid);
        assert_eq!(run.labels[MANAGED_LABEL], "true");
        assert_eq!(
            fixture.task_record(&task).unwrap(),
            TaskRecord {
                kind: LastRunner::Container,
                image: Some(run.image.clone())
            }
        );
        assert_eq!(run.user, USER);
        assert_eq!(run.program, RUNNER_IN_CONTAINER);

        let backend = fixture.backend_ref();
        let storage = backend.storage_dir(&task);
        let dir = backend.store.workload_dir(&task, Role::Work);
        let secrets = dir.join("secrets");
        let mounts: Vec<(PathBuf, PathBuf, bool)> = run
            .mounts
            .iter()
            .map(|m| (m.source.clone(), m.target.clone(), m.read_only))
            .collect();
        let same = |path: PathBuf, read_only| (path.clone(), path, read_only);
        assert_eq!(
            mounts,
            [
                same(storage.clone(), false),
                same(dir.clone(), true),
                (
                    backend.config.program.clone(),
                    RUNNER_IN_CONTAINER.into(),
                    true
                ),
                same(fixture.root().join("config.yaml"), true),
                same(secrets.clone(), true),
                same(fixture.root().join("project"), true),
            ]
        );
        assert_eq!(run.workdir.as_deref(), Some(storage.as_path()));
        assert_eq!(arg_after(run, "--home"), ["private"]);
        assert_eq!(arg_after(run, "--secrets-dir"), [secrets.to_str().unwrap()]);
        assert!(
            arg_after(run, "--deliver-secret").is_empty(),
            "the runner delivers the environment's secrets itself"
        );
        assert_eq!(
            fs::read_to_string(secrets.join("claude-token")).unwrap(),
            "oauth-secret"
        );
        assert_eq!(
            fs::read_to_string(secrets.join("db-password")).unwrap(),
            "db-secret",
            "an image-level secret is copied like a profile's"
        );

        // AE5: no host harness directory, no host HOME, keys or socket.
        for flag in [
            "--codex-home",
            "--claude-config-dir",
            "--claude-profile-source",
            "--read-only",
        ] {
            assert!(!run.args.iter().any(|arg| arg == flag), "{flag}");
        }
        for mount in &run.mounts {
            let source = mount.source.display().to_string();
            assert_ne!(mount.source, fixture.root().join("home"));
            assert!(
                !source.contains(".ssh") && !source.contains("docker.sock"),
                "{source}"
            );
        }
        for (name, _) in &run.env {
            assert!(
                name == WORKLOAD_MARK_ENV || !name.starts_with("NARSOR_"),
                "{name}"
            );
            for forbidden in [
                "PATH",
                "HOME",
                "USER",
                "ANTHROPIC_API_KEY",
                "CODEX_API_KEY",
                "OPENAI_API_KEY",
            ] {
                assert_ne!(name, forbidden);
            }
            assert!(!name.starts_with("XDG_"), "{name}");
        }
        assert!(run
            .env
            .iter()
            .any(|(name, value)| name == WORKLOAD_MARK_ENV && *value == state.uid));
        assert!(
            run.env.iter().any(|(name, _)| name == "ARGS_FILE"),
            "configured"
        );
        assert!(!run
            .env
            .iter()
            .any(|(_, value)| value.contains("oauth-secret")));
        assert_paths_mounted(run);
    }

    /// AE2 and the refusals of KTD8 and KTD10: each a
    /// readable problem, with nothing created and no host runner. A
    /// daemon that does not answer is the one transient refusal.
    /// A scanner that gives every host one key.
    #[derive(Debug)]
    struct OneKeyScanner;

    impl crate::ssh_host_keys::HostKeyScanner for OneKeyScanner {
        fn scan(
            &self,
            host: &str,
            _port: u16,
        ) -> Result<Vec<String>, crate::ssh_host_keys::ScanError> {
            Ok(vec![format!("{host} ssh-ed25519 AAAAkey")])
        }
    }

    /// A Docker task waits until the key of its SSH host is recorded, and its
    /// container gets exactly the recorded lines. The forget command alone
    /// makes the runner check strictly, so a host without a recorded key is
    /// refused there and never trusted at the first connection.
    #[tokio::test]
    async fn a_docker_task_accepts_only_the_recorded_ssh_host_keys() {
        use narsor_controller_runtime::backend::PreLaunch;
        use narsor_model::domain::GitIdentity;

        let mut fixture = Fixture::new();
        fixture.store().set("claude-token", "t").unwrap();
        fixture.scratch.backend = fixture.backend_with(|config| {
            config.ssh_host_keys = Some(crate::ssh_host_keys::SshHostKeys::with_scanner(
                config.state.ssh_known_hosts_file(),
                "narsor-cli ssh-host-key forget",
                Arc::new(OneKeyScanner),
            ));
        });
        let launch = |key: &str| {
            let mut launch = fixture.default_launch(key);
            let mut spec: TaskLaunchSpec = serde_json::from_value(launch.launch_spec).unwrap();
            spec.workspace = TaskWorkspace::single(TaskRepository::new(
                "project",
                TaskRepositorySource::Git(Box::new(GitIdentity {
                    repository: None,
                    remote_url: "git@git.example.com:team/a.git".into(),
                    commit: String::new(),
                    git_ref: None,
                    ref_origin: None,
                    credential: None,
                })),
            ));
            launch.launch_spec = serde_json::to_value(&spec).unwrap();
            (launch, spec)
        };
        let started = |key: &'static str| {
            let (fixture, launch) = (&fixture, launch(key).0);
            async move {
                let task = fixture.task(key);
                fixture
                    .backend_ref()
                    .provision(&task, &launch)
                    .await
                    .unwrap();
                fixture.settled(&task).await;
                fixture.docker.runs().pop().expect("a container ran")
            }
        };

        let unknown = started("task-1").await;
        assert_eq!(
            arg_after(&unknown, "--ssh-forget-command"),
            ["narsor-cli ssh-host-key forget"]
        );
        assert!(arg_after(&unknown, "--ssh-known-host").is_empty());

        let (task, spec) = (fixture.task("task-2"), launch("task-2").1);
        let first = fixture.backend_ref().pre_launch(&task.task_id, &spec).await;
        assert!(matches!(first, PreLaunch::Wait { .. }), "{first:?}");
        let deadline = Instant::now() + Duration::from_secs(5);
        while fixture.backend_ref().pre_launch(&task.task_id, &spec).await != PreLaunch::Proceed {
            assert!(Instant::now() < deadline, "the key was never recorded");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let recorded = started("task-2").await;
        assert_eq!(
            arg_after(&recorded, "--ssh-known-host"),
            ["git.example.com ssh-ed25519 AAAAkey"]
        );
    }

    #[tokio::test]
    async fn the_docker_mode_refuses_what_it_cannot_run_without_a_host_fallback() {
        use narsor_controller_runtime::backend::BackendErrorKind::{Rejected, Transient};
        use narsor_controller_runtime::backend::ProvisioningFailureCause::ImageUnavailable;
        type Setup = fn(&Fixture);
        let healthy: Setup = |fixture| fixture.store().set("claude-token", "t").unwrap();
        type Launch = Box<dyn Fn(&Fixture) -> WorkloadLaunch>;
        let default: fn() -> Launch = || Box::new(|fixture| fixture.default_launch("task-1"));
        // #308: an image the daemon cannot give is named as such.
        let cases: Vec<(&str, Setup, Launch, &str, _, _)> = vec![
            (
                "docker not installed",
                |fixture| {
                    fixture.docker.set_not_installed();
                    fixture.store().set("claude-token", "t").unwrap();
                },
                default(),
                "docker not found",
                Rejected,
                None,
            ),
            (
                "rootless docker",
                |fixture| {
                    fixture.docker.set_rootless();
                    fixture.store().set("claude-token", "t").unwrap();
                },
                default(),
                "rootless",
                Rejected,
                None,
            ),
            (
                "unreachable daemon",
                |fixture| {
                    fixture.docker.set_unreachable(true);
                    fixture.store().set("claude-token", "t").unwrap();
                },
                default(),
                "cannot be reached",
                Transient,
                None,
            ),
            (
                "no task image",
                healthy,
                Box::new(|fixture| {
                    fixture.launch("task-1", ResolvedEnvironment::harness_only("claude-code"))
                }),
                "then run `narsor-cli task refresh-env task-1`",
                Rejected,
                Some(ImageUnavailable),
            ),
            (
                "a published local image that is not in the daemon",
                healthy,
                Box::new(|fixture| {
                    let gone = format!("sha256:{}", "9".repeat(64));
                    fixture.launch("task-1", fixture.pinning(&gone, &gone))
                }),
                "approve the catalogue again, which builds it",
                Rejected,
                Some(ImageUnavailable),
            ),
            (
                "a sealed definition without an image of it (KTD5)",
                healthy,
                Box::new(|fixture| {
                    let mut environment = ResolvedEnvironment::harness_only("claude-code");
                    environment.task_image = Some(fixture.sealed_image());
                    fixture.launch("task-1", environment)
                }),
                "then run `narsor-cli task refresh-env task-1`",
                Rejected,
                Some(ImageUnavailable),
            ),
            (
                "a secret missing from the store",
                |_| {},
                default(),
                "narsor-cli secret set claude-token --runtime runner",
                Rejected,
                None,
            ),
            (
                "a local workspace source over the controller's directory",
                healthy,
                Box::new(|fixture| {
                    let environment = fixture.environment();
                    fixture.launch_from("task-1", environment, &fixture.root().join("state"))
                }),
                "overlaps Narsor's protected directory",
                Rejected,
                None,
            ),
            (
                "a local workspace source that holds the automations' secrets",
                |fixture| {
                    fixture.store().set("claude-token", "t").unwrap();
                    fs::create_dir_all(fixture.root().join("automation-secrets")).unwrap();
                },
                Box::new(|fixture| {
                    let environment = fixture.environment();
                    let secrets = fixture.root().join("automation-secrets");
                    fixture.launch_from("task-1", environment, &secrets)
                }),
                "overlaps Narsor's protected directory",
                Rejected,
                None,
            ),
        ];
        for (case, setup, launch, expected, kind, cause) in cases {
            let fixture = Fixture::new();
            setup(&fixture);
            let task = fixture.task("task-1");
            let launch = launch(&fixture);

            let refused = fixture
                .backend_ref()
                .provision(&task, &launch)
                .await
                .expect_err(case);

            assert_eq!(refused.kind, kind, "{case}");
            assert_eq!(refused.cause, cause, "{case}");
            assert!(refused.message.contains(expected), "{case}: {refused}");
            let backend = fixture.backend_ref();
            assert!(!backend.storage_dir(&task).exists(), "{case}: no storage");
            assert!(
                !backend.store.workload_dir(&task, Role::Work).exists(),
                "{case}"
            );
            assert!(
                !fixture.root().join("args").exists(),
                "{case}: no host runner"
            );
            assert!(fixture.docker.runs().is_empty(), "{case}: no container");
        }
    }

    /// AE2 and R3: a daemon that stops answering is seen at the next task
    /// start, before the background check runs again: the start waits
    /// (transient), the backend reports "does not answer" with the last id,
    /// and the check is woken to the frequent interval.
    #[tokio::test]
    async fn a_task_start_that_finds_docker_down_reports_it_at_once() {
        use crate::local::docker_check::DockerCheckIntervals;
        use narsor_controller_runtime::backend::BackendErrorKind::Transient;
        let fixture = Fixture::new();
        fixture.store().set("claude-token", "t").unwrap();
        let mut config = (*fixture.backend_ref().config).clone();
        config.docker_check = DockerCheckIntervals {
            down: Duration::from_millis(20),
            up: Duration::from_secs(3600),
        };
        let backend = LocalBackend::new(config);
        let checker = backend.clone();
        tokio::task::spawn_blocking(move || checker.check_docker())
            .await
            .unwrap();
        assert_eq!(backend.docker_answers(), Some(true));
        let capability = backend.image_capability();

        fixture.docker.set_unreachable(true);
        let task = fixture.task("task-1");
        let refused = backend
            .provision(&task, &fixture.default_launch("task-1"))
            .await
            .expect_err("Docker does not answer");

        assert_eq!(refused.kind, Transient, "{refused}");
        assert_eq!(backend.docker_answers(), Some(false));
        assert!(capability.is_some());
        assert_eq!(
            backend.image_capability(),
            capability,
            "the last id is kept"
        );
        fixture.docker.set_unreachable(false);
        let answers = eventually(PATIENCE, || backend.docker_answers() == Some(true)).await;
        assert!(answers, "the woken check sees the daemon again");
    }

    /// AE1 and R3: a task paused in a container, resumed by a
    /// controller restarted in the process mode, runs as a host process
    /// with a warning that names it; the per-task record survived.
    #[tokio::test]
    async fn a_task_that_ran_in_a_container_resumes_as_a_host_process_with_a_warning() {
        let mut fixture = Fixture::new();
        fixture.store().set("claude-token", "t").unwrap();
        let (task, run) = fixture.running("task-1").await;

        let released = fixture.backend_ref().release_compute(&task).await.unwrap();
        assert_eq!(released, Removal::Removed);
        assert!(fixture.docker.container_names().is_empty());
        assert_eq!(
            fixture.task_record(&task).map(|record| record.kind),
            Some(LastRunner::Container),
            "the per-task record survives the release"
        );

        fixture.use_backend(false);
        let logs = Arc::new(Mutex::new(Vec::<u8>::new()));
        let writer = logs.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || LogWriter(writer.clone()))
            .with_ansi(false)
            .finish();
        let launch = fixture.default_launch("task-1");
        let resumed = tracing::subscriber::with_default(subscriber, || {
            fixture.backend_ref().create(&task, &launch, false)
        })
        .unwrap();

        assert_eq!(resumed.workload.phase, WorkloadPhase::Running);
        assert!(
            fixture.backend_ref().runner_pid(&task).is_some(),
            "a host runner"
        );
        let logs = String::from_utf8(logs.lock().unwrap().clone()).unwrap();
        assert!(logs.contains("WARN"), "{logs}");
        assert!(
            logs.contains("task-1 last ran in a Docker container"),
            "{logs}"
        );
        assert_eq!(
            fixture.task_record(&task).unwrap(),
            TaskRecord {
                kind: LastRunner::Process,
                image: Some(run.image),
            }
        );
    }

    struct LogWriter(Arc<Mutex<Vec<u8>>>);

    impl io::Write for LogWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// KTD5: a task pinned to the sealed definition of an older version
    /// runs the image an older controller built for it (its cache entry,
    /// else its label), keeps it across a resume, and delivers the sealed
    /// secrets as before.
    #[tokio::test]
    async fn a_task_pinned_to_a_sealed_definition_keeps_the_image_built_for_it() {
        let fixture = Fixture::new();
        fixture.store().set("claude-token", "t").unwrap();
        let sealed = fixture.sealed_image();
        let hash = definition_hash(&sealed);
        let labels = |built_at: &str| {
            BTreeMap::from([
                (MANAGED_LABEL.to_string(), "true".to_string()),
                (DEFINITION_LABEL.to_string(), hash.clone()),
                (BUILT_AT_LABEL.to_string(), built_at.to_string()),
            ])
        };
        let older = fixture
            .docker
            .add_image("old:1", labels("2025-01-01T00:00:00Z"));
        let newest = fixture
            .docker
            .add_image("old:2", labels("2025-02-01T00:00:00Z"));
        let mut environment = ResolvedEnvironment::harness_only("claude-code");
        environment.task_image = Some(sealed);
        let task = fixture.task("task-1");
        let launch = fixture.launch("task-1", environment);

        fixture
            .backend_ref()
            .provision(&task, &launch)
            .await
            .unwrap();
        fixture.settled(&task).await.unwrap();

        let run = fixture.docker.runs().pop().unwrap();
        assert_eq!(
            run.image, newest,
            "the newest image labelled with the definition"
        );
        assert_eq!(
            arg_after(&run, "--deliver-secret"),
            ["claude-token=env:CLAUDE_CODE_OAUTH_TOKEN"]
        );

        // The cache entry of an older controller names the image to use;
        // the image the task last ran still wins on a resume.
        let images = fixture.state().images_dir();
        fs::create_dir_all(&images).unwrap();
        fs::write(
            images.join(format!("{hash}.json")),
            format!("{{\"image_id\": \"{older}\"}}"),
        )
        .unwrap();
        fixture.backend_ref().release_compute(&task).await.unwrap();
        fixture.backend_ref().resume(&task, &launch).await.unwrap();
        fixture.settled(&task).await.unwrap();
        assert_eq!(fixture.docker.runs().pop().unwrap().image, newest);

        let other = fixture.task("task-2");
        let other_launch = fixture.launch("task-2", launch_environment(&launch));
        fixture
            .backend_ref()
            .provision(&other, &other_launch)
            .await
            .unwrap();
        fixture.settled(&other).await.unwrap();
        assert_eq!(fixture.docker.runs().pop().unwrap().image, older);
    }

    /// The environment a launch carries.
    fn launch_environment(launch: &WorkloadLaunch) -> ResolvedEnvironment {
        serde_json::from_value::<TaskLaunchSpec>(launch.launch_spec.clone())
            .unwrap()
            .pinned_environment()
            .unwrap()
            .clone()
    }

    /// KTD12: garbage collection keeps every root (the images the records
    /// name, the images of the catalogue, the image of a definition a task
    /// asked for, a recent build) and removes only an old image of the
    /// instance that none of them names. An image that an older version built
    /// names a controller and no instance: it stays.
    #[tokio::test]
    async fn garbage_collection_removes_only_an_old_image_of_the_instance_that_nothing_names() {
        let fixture = Fixture::new();
        fixture.store().set("claude-token", "t").unwrap();
        let instance = InstanceId::generate();
        let ours = |built_at: &str, definition: Option<&str>| {
            let mut labels = BTreeMap::from([
                (MANAGED_LABEL.to_string(), "true".to_string()),
                (INSTANCE_LABEL.to_string(), instance.to_string()),
                (BUILT_AT_LABEL.to_string(), built_at.to_string()),
            ]);
            if let Some(hash) = definition {
                labels.insert(DEFINITION_LABEL.to_string(), hash.to_string());
            }
            labels
        };
        let sealed = fixture.sealed_image();
        let hash = definition_hash(&sealed);
        let pinned = fixture
            .docker
            .add_image("sealed:1", ours("2020-01-01T00:00:00Z", Some(&hash)));
        let old = fixture
            .docker
            .add_image("old:1", ours("2020-01-01T00:00:00Z", None));
        let recent = fixture
            .docker
            .add_image("recent:1", ours(&chrono::Utc::now().to_rfc3339(), None));
        let stranger = fixture.docker.add_image(
            "stranger:1",
            BTreeMap::from([(MANAGED_LABEL.to_string(), "true".to_string())]),
        );
        let of_an_older_version = fixture.docker.add_image(
            "older:1",
            BTreeMap::from([
                (MANAGED_LABEL.to_string(), "true".to_string()),
                (
                    "io.narsor.controller".to_string(),
                    image::controller_id(&fixture.state()),
                ),
                (
                    BUILT_AT_LABEL.to_string(),
                    "2020-01-01T00:00:00Z".to_string(),
                ),
            ]),
        );
        // A task pinned to the sealed definition asked for its image.
        let mut environment = ResolvedEnvironment::harness_only("claude-code");
        environment.task_image = Some(sealed);
        let task = fixture.task("task-1");
        fixture
            .backend_ref()
            .provision(&task, &fixture.launch("task-1", environment))
            .await
            .unwrap();

        // What clients built for approvals, all longer ago than the keep time.
        let approved = |name: &str, instance: &InstanceId| {
            let labels = [
                (MANAGED_LABEL, "true"),
                (INSTANCE_LABEL, instance.as_str()),
                (BUILT_AT_LABEL, "2020-01-01T00:00:00Z"),
            ];
            let labels = labels.map(|(label, value)| (label.to_string(), value.to_string()));
            fixture.docker.add_image(name, labels.into())
        };
        let previous = approved("previous:1", &instance);
        let unnamed = approved("unnamed:1", &instance);
        let other_instance = approved("other:1", &InstanceId::generate());

        let kept = KeptImages {
            instance,
            images: [previous.clone()].into(),
        };
        fixture.backend_ref().collect_images(kept).await;

        let left = fixture.docker.image_ids();
        for kept in [
            &fixture.published,
            &of_an_older_version,
            &pinned,
            &recent,
            &stranger,
            &previous,
            &other_instance,
        ] {
            assert!(left.contains(kept), "{kept} stays: {left:?}");
        }
        for gone in [&old, &unnamed] {
            assert!(!left.contains(gone), "only the old unnamed images go");
        }
    }

    /// D58: an unreachable daemon is "cannot tell", never a loss; a    /// D58: an unreachable daemon is "cannot tell", never a loss; a
    /// container that is gone, with its storage, is absent; an early
    /// exit with a loader error records why.
    #[tokio::test]
    async fn a_started_container_is_observed_without_guessing() {
        let fixture = Fixture::new();
        fixture.store().set("claude-token", "t").unwrap();
        let (task, run) = fixture.running("task-1").await;
        let backend = fixture.backend_ref();

        fixture.docker.set_unreachable(true);
        let unknown = backend.observe(&task).await.expect_err("cannot tell");
        assert_eq!(
            unknown.kind,
            narsor_controller_runtime::backend::BackendErrorKind::Transient
        );
        fixture.docker.set_unreachable(false);

        fixture
            .docker
            .set_container_state(&run.name, ContainerState::Exited(127));
        fixture.docker.set_container_logs(
            &run.name,
            "/opt/narsor/bin/narsor-runner: /lib/libc.so.6: version `GLIBC_2.39' not found",
        );
        let observed = backend.observe(&task).await.unwrap();
        assert_eq!(
            observed.workload.unwrap().phase,
            WorkloadPhase::Exited { code: Some(127) }
        );
        let record = backend
            .store
            .read_record(&task, Role::Work)
            .unwrap()
            .unwrap();
        let WorkloadKind::Container { container } = record.kind else {
            panic!("a container record");
        };
        assert!(
            container
                .problem
                .unwrap()
                .contains("cannot run in this image"),
            "the loader failure is recorded"
        );

        let (other, other_run) = fixture.running("task-2").await;
        fixture.docker.remove_container(&other_run.name).unwrap();
        let observed = backend.observe(&other).await.unwrap();
        assert_eq!(observed.workload, None);
        assert_eq!(observed.storage, StorageState::Present);
    }

    /// KTD1: the record's kind decides how a workload is removed, not
    /// the mode the controller runs in now.
    #[tokio::test]
    async fn a_workload_is_removed_the_way_its_record_says() {
        let mut fixture = Fixture::new();
        fixture.store().set("claude-token", "t").unwrap();

        // A container left by a Docker-mode controller, removed by a
        // process-mode one.
        let (task, run) = fixture.running("task-1").await;
        fixture.use_backend(false);
        let removed = fixture.backend_ref().release_compute(&task).await.unwrap();
        assert_eq!(removed, Removal::Removed);
        assert!(!fixture.docker.container_names().contains(&run.name));

        // A host runner left by a process-mode controller, removed by a
        // Docker-mode one.
        let other = fixture.task("task-2");
        fixture
            .backend_ref()
            .provision(&other, &fixture.default_launch("task-2"))
            .await
            .unwrap();
        let pid = fixture
            .backend_ref()
            .runner_pid(&other)
            .expect("a host runner");
        fixture.use_backend(true);
        let calls_before = fixture.docker.calls().len();
        let removed = fixture.backend_ref().release_compute(&other).await.unwrap();

        assert_eq!(removed, Removal::Removed);
        assert!(!process_alive(pid, None), "the process group was killed");
        assert!(!fixture.docker.calls()[calls_before..]
            .iter()
            .any(|call| matches!(call, DockerCall::RemoveContainer(_))));
    }

    /// A start refused because the published image is not in the daemon
    /// leaves no new task storage behind.
    #[tokio::test]
    async fn a_start_refused_for_a_missing_published_image_leaves_no_task_storage() {
        let fixture = Fixture::new();
        fixture.store().set("claude-token", "t").unwrap();
        let gone = format!("sha256:{}", "9".repeat(64));
        let task = fixture.task("task-1");

        let refused = fixture
            .backend_ref()
            .provision(
                &task,
                &fixture.launch("task-1", fixture.pinning(&gone, &gone)),
            )
            .await
            .expect_err("the image is gone");

        assert_eq!(
            refused.kind,
            narsor_controller_runtime::backend::BackendErrorKind::Rejected
        );
        assert!(!fixture.backend_ref().storage_dir(&task).exists());
    }

    /// KTD4: a controller restarted before the container started no
    /// longer holds the launch spec; the container waits until the
    /// controller fetched it again, then starts from it.
    #[tokio::test]
    async fn after_a_restart_the_container_starts_once_its_spec_is_fetched_again() {
        let mut fixture = Fixture::new();
        fixture.store().set("claude-token", "t").unwrap();
        let task = fixture.task("task-1");
        let launch = fixture.default_launch("task-1");
        fixture
            .backend_ref()
            .provision(&task, &launch)
            .await
            .unwrap();

        fixture.use_backend(true);
        let specs = fixture.backend_ref().launch_specs().expect("shared");
        let observed = fixture.backend_ref().observe(&task).await.unwrap();
        assert_eq!(observed.workload.unwrap().phase, WorkloadPhase::Starting);
        assert!(specs.is_requested(&task.task_id, launch.generation));
        assert!(fixture.docker.runs().is_empty(), "no start without a spec");

        specs.insert(&task.task_id, launch.generation, launch.launch_spec.clone());
        let state = fixture.settled(&task).await.unwrap();

        assert_eq!(state.phase, WorkloadPhase::Running);
        assert_eq!(fixture.docker.runs().len(), 1);
    }

    /// An image pull can outlast the credential issued at creation: the
    /// container starts only with a fresh one, issued for the same
    /// incarnation when the start asks for it, in the file the runner reads.
    /// The workload directory holds no launch spec, only its digest in the
    /// arguments (R5).
    #[tokio::test]
    async fn a_container_starts_with_a_credential_issued_at_its_start() {
        let fixture = Fixture::new();
        fixture.store().set("claude-token", "t").unwrap();
        let task = fixture.task("task-1");
        let launch = fixture.default_launch("task-1");
        fixture
            .backend_ref()
            .provision(&task, &launch)
            .await
            .unwrap();
        let specs = fixture.backend_ref().launch_specs().expect("shared");
        let deadline = Instant::now() + Duration::from_secs(10);
        while specs.credential_request(&task.task_id, 1).is_none() {
            assert!(Instant::now() < deadline, "no credential was asked for");
            fixture.backend_ref().observe(&task).await.unwrap();
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(fixture.docker.runs().is_empty(), "no start without it");
        assert_eq!(
            specs.credential_request(&task.task_id, 1).as_deref(),
            Some(launch.incarnation.as_str())
        );

        let state = fixture.settled(&task).await.unwrap();

        assert_eq!(state.phase, WorkloadPhase::Running);
        let dir = fixture.backend_ref().store.workload_dir(&task, Role::Work);
        assert_eq!(
            fs::read_to_string(dir.join("credential")).unwrap(),
            FRESH_CREDENTIAL
        );
        let run = &fixture.docker.runs()[0];
        assert_eq!(
            arg_after(run, "--launch-digest"),
            [launch.launch_digest().unwrap()]
        );
        assert!(!run.args.iter().any(|arg| arg == "--launch-spec"));
        assert!(!dir.join("launch-spec.json").exists());
    }

    /// A published registry image that is not in the daemon yet is pulled
    /// in the background: the start does not wait for it, the task waits
    /// in `Starting`, and the container starts on the pulled image.
    #[tokio::test]
    async fn a_registry_image_is_pulled_in_the_background_while_the_task_waits() {
        let fixture = Fixture::new();
        fixture.store().set("claude-token", "t").unwrap();
        let reference = format!("ghcr.io/acme/task-image@sha256:{}", "a".repeat(64));
        let digest = format!("sha256:{}", "a".repeat(64));
        let (release, wait) = mpsc::channel::<()>();
        let wait = Mutex::new(wait);
        fixture.docker.on_call(move |call| {
            if matches!(call, DockerCall::PullImage(_)) {
                let _ = wait.lock().unwrap().recv();
            }
        });
        let task = fixture.task("task-1");

        let started = Instant::now();
        let provisioned = fixture
            .backend_ref()
            .provision(
                &task,
                &fixture.launch("task-1", fixture.pinning(&reference, &digest)),
            )
            .await
            .unwrap();

        assert!(
            started.elapsed() < Duration::from_secs(2),
            "no wait for the pull"
        );
        assert_eq!(provisioned.workload.phase, WorkloadPhase::Starting);
        let observed = fixture.backend_ref().observe(&task).await.unwrap();
        assert_eq!(observed.workload.unwrap().phase, WorkloadPhase::Starting);
        assert!(fixture.docker.runs().is_empty());

        release.send(()).unwrap();
        let state = fixture.settled(&task).await.unwrap();
        assert_eq!(state.phase, WorkloadPhase::Running);
        let pulled = fixture
            .docker
            .inspect_image(&reference)
            .unwrap()
            .unwrap()
            .id;
        assert_eq!(fixture.docker.runs()[0].image, pulled);
    }

    /// The registry reference and digest of a published image that is not
    /// in the daemon yet.
    fn registry_image() -> (String, String) {
        (
            format!("ghcr.io/acme/task-image@sha256:{}", "b".repeat(64)),
            format!("sha256:{}", "b".repeat(64)),
        )
    }

    impl Fixture {
        /// Provisions `key` on the registry image `reference`.
        async fn provision_on(&self, key: &str, reference: &str, digest: &str) -> TaskResources {
            let task = self.task(key);
            let provisioned = self
                .backend_ref()
                .provision(&task, &self.launch(key, self.pinning(reference, digest)))
                .await
                .expect("the launch is not refused");
            assert_eq!(provisioned.workload.phase, WorkloadPhase::Starting);
            task
        }

        /// The pull calls made so far.
        fn pulls(&self) -> usize {
            self.docker
                .calls()
                .iter()
                .filter(|call| matches!(call, DockerCall::PullImage(_)))
                .count()
        }

        /// Observes `task` for `period`; it stays `Starting` all along.
        async fn stays_starting(&self, task: &TaskResources, period: Duration) {
            let until = Instant::now() + period;
            while Instant::now() < until {
                let observed = self.backend_ref().observe(task).await.unwrap();
                assert_eq!(
                    observed.workload.unwrap().phase,
                    WorkloadPhase::Starting,
                    "the task keeps waiting for its image"
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    }

    /// AE1 (R1, R2): a registry that refuses pulls for a while delays the
    /// task, which waits in `Starting` while the pull runs again, and
    /// starts once the registry recovers.
    #[tokio::test]
    async fn a_registry_outage_shorter_than_the_window_only_delays_the_task() {
        let fixture = Fixture::new();
        fixture.store().set("claude-token", "t").unwrap();
        let (reference, digest) = registry_image();
        fixture.docker.fail_pulls(Some(
            "received unexpected HTTP status: 503 Service Unavailable",
        ));

        let task = fixture.provision_on("task-1", &reference, &digest).await;
        fixture
            .stays_starting(&task, TEST_SCHEDULE.window / 3)
            .await;
        assert!(fixture.pulls() >= 2, "the pull ran again");
        fixture.docker.fail_pulls(None);

        let state = fixture.settled(&task).await.unwrap();
        assert_eq!(state.phase, WorkloadPhase::Running);
    }

    /// AE2-AE4 (R3, R5, R6): a pull the registry refuses for the whole
    /// window ends the waiting task with the registry's error, as a lost
    /// workload (exited, storage present) whose image is unavailable, so
    /// it is not resumed automatically (#308). The failure is not kept: a
    /// new launch of the image pulls again once the registry works.
    #[tokio::test]
    async fn a_refused_pull_ends_the_task_after_its_window_and_a_new_launch_pulls_again() {
        let fixture = Fixture::new();
        fixture.store().set("claude-token", "t").unwrap();
        let (reference, digest) = registry_image();
        fixture
            .docker
            .fail_pulls(Some("unauthorized: authentication required"));
        let started = Instant::now();
        let task = fixture.provision_on("task-1", &reference, &digest).await;

        let state = fixture.settled(&task).await.unwrap();

        assert!(
            started.elapsed() >= TEST_SCHEDULE.window,
            "not before the window ran out"
        );
        assert!(
            matches!(state.phase, WorkloadPhase::Exited { .. }),
            "{state:?}"
        );
        let observed = fixture.backend_ref().observe(&task).await.unwrap();
        assert_eq!(observed.storage, StorageState::Present, "a lost workload");
        let problem = state.problem.expect("why it ended");
        assert_eq!(problem.cause, ProvisioningFailureCause::ImageUnavailable);
        assert!(problem.message.contains(&reference), "{problem:?}");
        assert!(problem.message.contains("unauthorized"), "{problem:?}");

        fixture.docker.fail_pulls(None);
        let again = fixture.provision_on("task-2", &reference, &digest).await;
        let state = fixture.settled(&again).await.unwrap();
        assert_eq!(state.phase, WorkloadPhase::Running);
    }

    /// #308: a container that still waits for its image, whose spec fetched
    /// again after a restart names a sealed definition with no image left,
    /// ends as a lost workload whose image is unavailable, so it is not
    /// resumed automatically.
    #[tokio::test]
    async fn a_waiting_container_whose_run_image_is_gone_after_a_restart_ends_with_the_cause() {
        let mut fixture = Fixture::new();
        fixture.store().set("claude-token", "t").unwrap();
        let (reference, digest) = registry_image();
        let task = fixture.provision_on("task-1", &reference, &digest).await;

        fixture.use_backend(true);
        let mut environment = ResolvedEnvironment::harness_only("claude-code");
        environment.task_image = Some(fixture.sealed_image());
        let spec = fixture.launch("task-1", environment).launch_spec;
        let specs = fixture.backend_ref().launch_specs().expect("shared");
        specs.insert(&task.task_id, 1, spec);
        let state = fixture.settled(&task).await.unwrap();

        assert!(
            matches!(state.phase, WorkloadPhase::Exited { .. }),
            "{state:?}"
        );
        let problem = state.problem.expect("why it ended");
        assert_eq!(problem.cause, ProvisioningFailureCause::ImageUnavailable);
        assert!(
            problem.message.contains("no image of it is left"),
            "{problem:?}"
        );
        assert!(fixture.docker.runs().is_empty(), "no container");
    }

    /// AE5 (R8): a daemon that does not answer the pull keeps the task
    /// waiting past the registry window, and the pull runs again once it
    /// answers.
    #[tokio::test]
    async fn an_unreachable_daemon_keeps_the_task_waiting_past_the_registry_window() {
        let fixture = Fixture::new();
        fixture.store().set("claude-token", "t").unwrap();
        let (reference, digest) = registry_image();
        fixture.docker.fail_pulls(Some("connection reset by peer"));
        let task = fixture.provision_on("task-1", &reference, &digest).await;
        assert!(eventually(PATIENCE, || fixture.pulls() >= 1).await);

        fixture
            .docker
            .fail_pulls_with(Some(DockerError::Unreachable("no answer".into())));
        fixture
            .stays_starting(&task, TEST_SCHEDULE.window * 2)
            .await;
        fixture.docker.fail_pulls(None);

        let state = fixture.settled(&task).await.unwrap();
        assert_eq!(state.phase, WorkloadPhase::Running);
    }

    /// R5: a retry window that ran out with no task observing it does not
    /// end a new launch after one attempt; the launch gets a window of its
    /// own.
    #[tokio::test]
    async fn a_launch_after_an_unobserved_window_gets_a_window_of_its_own() {
        let fixture = Fixture::new();
        fixture.store().set("claude-token", "t").unwrap();
        let (reference, digest) = registry_image();
        fixture.docker.fail_pulls(Some("connection reset by peer"));
        fixture.provision_on("task-1", &reference, &digest).await;
        assert!(eventually(PATIENCE, || fixture.pulls() >= 1).await);
        tokio::time::sleep(TEST_SCHEDULE.window + Duration::from_millis(100)).await;

        let task = fixture.provision_on("task-2", &reference, &digest).await;

        fixture
            .stays_starting(&task, TEST_SCHEDULE.window / 3)
            .await;
        fixture.docker.fail_pulls(None);
        let state = fixture.settled(&task).await.unwrap();
        assert_eq!(state.phase, WorkloadPhase::Running);
    }

    /// R7: during a retry delay, an image that came into the daemon by
    /// other means (a manual `docker pull`) is used at once.
    #[tokio::test]
    async fn an_image_pulled_by_hand_during_a_retry_delay_is_used_at_once() {
        let mut fixture = Fixture::new();
        fixture.schedule.first_delay = Duration::from_secs(60);
        fixture.schedule.window = Duration::from_secs(600);
        fixture.use_backend(true);
        fixture.store().set("claude-token", "t").unwrap();
        let (reference, digest) = registry_image();
        fixture.docker.fail_pulls(Some("connection reset by peer"));
        let task = fixture.provision_on("task-1", &reference, &digest).await;
        assert!(eventually(PATIENCE, || fixture.pulls() >= 1).await);
        fixture
            .stays_starting(&task, Duration::from_millis(50))
            .await;

        fixture.docker.add_image(&reference, BTreeMap::new());

        let state = fixture.settled(&task).await.unwrap();
        assert_eq!(state.phase, WorkloadPhase::Running);
        assert_eq!(fixture.pulls(), 1, "no second pull");
    }

    /// A relative storage root (the server's default layout) still gives
    /// the container absolute mount sources and workdir.
    #[tokio::test]
    async fn a_relative_storage_root_gives_the_container_absolute_paths() {
        let mut fixture = Fixture::new();
        fixture.store().set("claude-token", "t").unwrap();
        let mut config = (*fixture.backend(true).config).clone();
        let up = std::env::current_dir()
            .unwrap()
            .components()
            .skip(1)
            .map(|_| "..")
            .collect::<PathBuf>();
        let relative = up.join(fixture.root().strip_prefix("/").unwrap());
        assert!(relative.is_relative());
        config.state = ControllerStatePaths::new(relative.join("state"));
        config.work = ControllerWorkPaths::new(relative.join("work"));
        fixture.scratch.backend = LocalBackend::new(config);

        let (_, run) = fixture.running("task-1").await;

        for mount in &run.mounts {
            assert!(mount.source.is_absolute(), "{}", mount.source.display());
        }
        assert!(run.workdir.unwrap().is_absolute());
    }

    /// Waits, in real time, up to `limit` for `check`.
    async fn eventually(limit: Duration, check: impl Fn() -> bool) -> bool {
        let deadline = Instant::now() + limit;
        while !check() {
            if Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        true
    }

    /// How long a wake or a follow that should come may take.
    const PATIENCE: Duration = Duration::from_secs(10);

    /// Whether the backend was woken since its last wake was taken. A wake
    /// is kept until taken, so once the follower handled an event this says
    /// whether that event woke it, without waiting for anything.
    async fn woken(backend: &LocalBackend) -> bool {
        tokio::time::timeout(Duration::ZERO, backend.changed())
            .await
            .is_ok()
    }

    /// R4: a managed container that dies wakes the controller, whose
    /// observation then sees it exited; an event of a container without the
    /// managed label wakes nothing.
    #[tokio::test]
    async fn a_managed_containers_death_wakes_the_controller_and_a_strangers_does_not() {
        let fixture = Fixture::new();
        fixture.store().set("claude-token", "t").unwrap();
        let (task, run) = fixture.running("task-1").await;
        let backend = fixture.backend_ref();
        // The start found the daemon answering: a first report, which wakes.
        woken(backend).await;
        assert!(!woken(backend).await, "nothing yet");

        fixture
            .docker
            .emit_event("die", "someone-elses", BTreeMap::new());
        let handled = eventually(PATIENCE, || fixture.docker.events_handled() == 1).await;
        assert!(handled, "the follower saw the event");
        assert!(!woken(backend).await, "not a managed container");

        fixture.docker.kill_container(&run.name);
        fixture
            .docker
            .emit_event("die", &run.name, run.labels.clone());
        tokio::time::timeout(PATIENCE, backend.changed())
            .await
            .expect("woken by the death");

        let observed = backend.observe(&task).await.unwrap().workload.unwrap();
        assert_eq!(observed.phase, WorkloadPhase::Exited { code: Some(137) });
    }

    /// An event stream that ends is followed again, and wakes as before.
    #[tokio::test]
    async fn an_ended_event_stream_is_followed_again() {
        let fixture = Fixture::new();
        let backend = fixture.backend_ref();
        assert!(!woken(backend).await, "nothing yet");
        assert!(eventually(PATIENCE, || fixture.docker.event_follows() == 1).await);

        fixture.docker.end_event_stream();

        assert!(
            eventually(PATIENCE, || fixture.docker.event_follows() == 2).await,
            "followed again"
        );
        let labels = BTreeMap::from([(MANAGED_LABEL.to_string(), "true".to_string())]);
        fixture.docker.emit_event("die", "narsor-task-1", labels);
        tokio::time::timeout(PATIENCE, backend.changed())
            .await
            .expect("woken after the restart");
    }
}
