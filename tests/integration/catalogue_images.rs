//! The images of an approval: when one is built, where it goes, which
//! scripts run for it, and what a cancel, a signal or a kill leaves.
//!
//! The server is the real API. The container engine is the in-memory fake or,
//! where processes count, a shell script in place of `docker`.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::Arc;
use std::time::{Duration, Instant};

use narsor_catalog::sets::GitSetFetcher;
use narsor_catalog_client::images::{Connect, EngineSettings, LocalEngine};
use narsor_catalog_client::{
    unsent_images, CatalogueClient, CatalogueServer, ClientOptions, Error, FetcherFor, JobResult,
    LastCheckView, Overview, Prompts, Selection, Shown, StopSignals,
};
use narsor_docker::docker::{DockerCli, DockerTransport};
use narsor_docker::docker_fake::{DockerCall, FakeDocker};
use narsor_docker::task_image::INSTANCE_LABEL;
use narsor_model::domain::ImageReference;
use narsor_protocol::controller::{ImageCapability, ImageUser, RuntimeKind, TaskImageReference};
use narsor_shared::config::local_controller::ContainerEngine;
use tokio::io::AsyncReadExt as _;
use tokio::net::TcpListener;

use crate::catalogue_approval::{consents, docker, workflow, write, Instance, TempDir, Write};

/// Longer than any step takes; passed only by a failure.
const LIMIT: Duration = Duration::from_secs(30);

fn wait_until(what: &str, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + LIMIT;
    while !condition() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Whether a process still does something: a dead one that nobody reaped yet
/// does not.
fn is_running(pid: &str) -> bool {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
    let state = stat.rsplit(") ").next().unwrap_or_default();
    !state.is_empty() && !state.starts_with('Z')
}

/// Any engine of the computer is `docker`.
fn always(docker: &Arc<FakeDocker>) -> Connect {
    let docker = docker.clone();
    Arc::new(move |_, _, _| docker.clone() as Arc<dyn DockerTransport>)
}

/// `docker` is the shell script `program`.
fn program(program: PathBuf) -> Connect {
    Arc::new(move |_, cancel, output| {
        let cli = DockerCli::for_client(ContainerEngine::Docker, cancel, output);
        Arc::new(cli.running(&program))
    })
}

/// For a folder without catalog sets.
fn no_fetch() -> FetcherFor {
    Arc::new(|_, _| Arc::new(GitSetFetcher::for_local_tests()))
}

/// A computer of the owner with the real image engine.
struct Computer {
    home: PathBuf,
    client: CatalogueClient,
}

impl Computer {
    fn new(
        home: PathBuf,
        server: Arc<dyn CatalogueServer>,
        settings: EngineSettings,
        connect: Connect,
        fetcher: FetcherFor,
    ) -> Self {
        let client = CatalogueClient::new(ClientOptions {
            state_root: home.join("state"),
            folder: home.join("catalog"),
            address: "https://narsor.example.com".to_string(),
            server,
            engine: Arc::new(LocalEngine::with_connect(settings, connect)),
            fetcher,
            local_secrets: None,
            home: None,
        });
        Self { home, client }
    }

    fn with_docker(home: PathBuf, server: Arc<Instance>, docker: &Arc<FakeDocker>) -> Self {
        docker.set_daemon_id("D");
        let settings = EngineSettings::default();
        Self::new(home, server, settings, always(docker), no_fetch())
    }

    fn write(&self, path: &str, text: &str) {
        write(&self.home.join("catalog"), path, text);
    }

    /// A runtime for each kind, with a component of its own. The `version`
    /// script of a component notes its run and prints the file `version`.
    fn fill(&self) {
        self.write("workflows/wf.yaml", &workflow("wf", 1));
        for (runtime, component) in [("runner", "tool"), ("automation", "helper")] {
            self.write(
                &format!("runtime/runtime-{runtime}.yaml"),
                &format!("base: debian:trixie-slim\ncomponents: [{component}]\n"),
            );
            let dir = format!("runtime/components/{component}");
            self.write(
                &format!("{dir}/component.yaml"),
                "install: install.sh\nversion: version.sh\n",
            );
            self.write(&format!("{dir}/install.sh"), "install it\n");
            let home = self.home.display();
            let script = format!("echo {component} >> {home}/runs\ncat {home}/version\n");
            self.write(&format!("{dir}/version.sh"), &script);
        }
        self.publish_upstream("1");
    }

    fn publish_upstream(&self, version: &str) {
        fs::write(self.home.join("version"), version).unwrap();
    }

    fn script_runs(&self) -> usize {
        let runs = fs::read_to_string(self.home.join("runs")).unwrap_or_default();
        runs.lines().count()
    }

    async fn overview(&self) -> Overview {
        self.client.refresh(&Selection::default()).await.unwrap()
    }

    async fn start_approval(&self) {
        let proposal = self.overview().await.proposal.unwrap();
        let agreed = consents(&proposal);
        let all = Selection::default();
        let started = self.client.approve(&proposal.id, &all, &agreed).await;
        started.unwrap_or_else(|error| panic!("{error}"));
    }

    async fn approve(&self) -> JobResult {
        self.start_approval().await;
        self.client.wait_job().await.unwrap()
    }

    async fn is_approved(&self) {
        let result = self.approve().await;
        assert!(
            matches!(result, JobResult::Approved { .. }),
            "{result:?} {:?}",
            self.client.job()
        );
    }

    async fn failure(&self) -> String {
        match self.approve().await {
            JobResult::Failed {
                message,
                is_kept: false,
                ..
            } => message.to_string(),
            other => panic!("{other:?}"),
        }
    }

    /// What is left in the directories of staged catalogues and of builds.
    async fn staged(&self) -> usize {
        let instance = self.overview().await.instance;
        staged(&self.home, instance.as_str())
    }
}

fn staged(home: &Path, instance: &str) -> usize {
    let state = home.join("state/narsor-catalogue").join(instance);
    fs::read_dir(state.join("staging")).unwrap().count()
}

#[tokio::test]
async fn only_a_runtime_whose_definition_changed_gets_a_new_image() {
    let root = TempDir::new();
    let instance = Instance::start(root.0.join("server")).await;
    let docker_fake = Arc::new(FakeDocker::new());
    let owner = Computer::with_docker(root.0.join("a"), instance.clone(), &docker_fake);
    owner.fill();

    // A controller in process mode needs no engine.
    instance.set_target(Some(ImageCapability::None));
    owner.is_approved().await;
    assert_eq!(docker_fake.calls().len() + owner.script_runs(), 0);

    instance.set_target(Some(docker()));
    owner.is_approved().await;
    let builds = docker_fake.builds();
    assert_eq!(builds.len(), 2);
    let id = owner.overview().await.instance.to_string();
    assert_eq!(builds[0].labels[INSTANCE_LABEL], id);
    assert_eq!(builds[0].build_args[0].1, "1", "the version of the tool");
    let both = instance.active().await.content.images;

    owner.write("workflows/wf.yaml", &workflow("wf", 2));
    owner.is_approved().await;
    assert_eq!(docker_fake.builds().len(), 2);
    assert_eq!(instance.active().await.content.images, both);

    let install = "runtime/components/helper/install.sh";
    owner.write(install, "install it better\n");
    owner.is_approved().await;
    assert_eq!(docker_fake.builds().len(), 3);
    let images = instance.active().await.content.images;
    assert_eq!(
        images[&RuntimeKind::Runner.into()],
        both[&RuntimeKind::Runner.into()]
    );
    let new = &images[&RuntimeKind::Automation.into()].image;
    assert_ne!(new, &both[&RuntimeKind::Automation.into()].image);

    // A build that fails sends nothing and leaves nothing.
    let before = instance.active().await;
    docker_fake.fail_builds(Some(
        "cannot fetch https://me:hunter2@git.example.com/x\nexit code 1",
    ));
    owner.write(install, "install it badly\n");
    let why = owner.failure().await;
    assert!(
        why.contains("exit code 1") && !why.contains("hunter2"),
        "{why}"
    );
    assert_eq!(instance.active().await, before);
    assert!(owner.overview().await.unsent.is_none());
    assert_eq!(owner.staged().await, 0);
}

#[tokio::test]
async fn an_approved_image_that_was_deleted_is_built_again() {
    let root = TempDir::new();
    let instance = Instance::start(root.0.join("server")).await;
    let docker_fake = Arc::new(FakeDocker::new());
    let owner = Computer::with_docker(root.0.join("a"), instance.clone(), &docker_fake);
    owner.fill();
    instance.set_target(Some(docker()));
    owner.is_approved().await;
    let images = instance.active().await.content.images;
    let runner = images[&RuntimeKind::Runner.into()].image.as_str().unwrap();
    let has_changes = || async { owner.overview().await.proposal.unwrap().has_changes };
    assert!(!has_changes().await);

    docker_fake.remove_image(runner).unwrap();
    // An engine that cannot tell gives no reason for a build.
    docker_fake.set_unreachable(true);
    assert!(!has_changes().await);
    docker_fake.set_unreachable(false);
    docker_fake.set_daemon_id("other");
    assert!(!has_changes().await);
    docker_fake.set_daemon_id("D");

    owner.is_approved().await;
    assert_eq!(docker_fake.builds().len(), 3, "only the deleted one");
    assert!(!has_changes().await);
}

#[tokio::test]
async fn a_finished_build_is_sent_again_without_a_new_one_and_its_images_are_known() {
    let root = TempDir::new();
    let instance = Instance::start(root.0.join("server")).await;
    let docker_fake = Arc::new(FakeDocker::new());
    let owner = Computer::with_docker(root.0.join("a"), instance.clone(), &docker_fake);
    owner.fill();
    let state = owner.home.join("state");
    let id = owner.overview().await.instance;
    assert_eq!(unsent_images(&state)[&id], [].into());

    *instance.next_write.lock().unwrap() = Write::IsNotReceived;
    let failed = owner.approve().await;
    assert!(matches!(failed, JobResult::Failed { is_kept: true, .. }));
    let unsent = unsent_images(&state).remove(&id).unwrap();

    let kept = owner.overview().await.unsent.unwrap();
    owner.client.send_unsent(kept.built_at).await.unwrap();
    let sent = owner.client.wait_job().await.unwrap();
    assert!(matches!(sent, JobResult::Approved { .. }), "{sent:?}");
    assert_eq!(docker_fake.builds().len(), 2, "no new build");
    let images = instance.active().await.content.images;
    let sent = images.values().filter_map(|record| record.image.as_str());
    assert_eq!(unsent, sent.map(str::to_string).collect());
    assert_eq!(unsent_images(&state)[&id], [].into());

    // An unsent version that cannot be read is not the same as none.
    let file = state.join("narsor-catalogue").join(id.as_str());
    fs::write(file.join("unsent.json"), "{").unwrap();
    assert!(!unsent_images(&state).contains_key(&id));
}

#[tokio::test]
async fn each_runtime_kind_is_pushed_to_its_own_repository_where_the_owner_says() {
    let root = TempDir::new();
    let instance = Instance::start(root.0.join("server")).await;
    let docker_fake = Arc::new(FakeDocker::new());
    let home = root.0.join("a");
    // Each is a new start of the client, with its settings.
    let with_registry = |registry: Option<&str>| {
        let settings = EngineSettings {
            engine: None,
            registry: registry.map(str::to_string),
        };
        let connect = always(&docker_fake);
        Computer::new(
            home.clone(),
            instance.clone(),
            settings,
            connect,
            no_fetch(),
        )
    };
    let owner = with_registry(None);
    owner.fill();
    let user = ImageUser {
        uid: 1000,
        gid: 1000,
    };
    for target in [docker(), ImageCapability::Registry { user }] {
        instance.set_target(Some(target));
        let why = owner.failure().await;
        assert!(why.contains("client.image.registry"), "{why}");
    }
    let why = with_registry(Some("me:hunter2@registry.example/team"))
        .failure()
        .await;
    assert!(
        why.contains("credentials") && !why.contains("hunter2"),
        "{why}"
    );
    assert_eq!(owner.script_runs(), 0, "nothing runs for a useless build");

    docker_fake.fail_pushes(Some("denied"));
    let why = with_registry(Some("registry.example/team/"))
        .failure()
        .await;
    assert!(why.contains("denied") && why.contains("log in to registry.example"));
    docker_fake.fail_pushes(None);

    // The repository, the tag and the digest of a pushed reference.
    let parts = |record: &TaskImageReference| match record {
        TaskImageReference::Registry { reference } => {
            let parsed = ImageReference::parse(reference).unwrap();
            let digest = parsed.digest.clone().unwrap();
            let tag = parsed.tag.clone().unwrap();
            assert_eq!(reference, &format!("{}:{tag}@{digest}", parsed.repository));
            (parsed.repository, tag, digest)
        }
        other => panic!("{other:?}"),
    };
    // Without the setting the last push counts.
    for (registry, version) in [(Some("registry.example/team/"), 2), (None, 3)] {
        let owner = with_registry(registry);
        owner.write(
            "runtime/components/tool/install.sh",
            &format!("install {version}\n"),
        );
        owner.is_approved().await;
        let images = instance.active().await.content.images;
        for (kind, repository) in [
            (
                RuntimeKind::Runner,
                "registry.example/team/narsor-runner-image",
            ),
            (
                RuntimeKind::Automation,
                "registry.example/team/narsor-automation-image",
            ),
        ] {
            let (found, tag, _digest) = parts(&images[&kind.into()].image);
            assert_eq!(found, repository);
            assert!(tag.starts_with("local-"), "{tag}");
            assert!(
                !tag.contains("runner-") && !tag.contains("automation-"),
                "{tag}"
            );
            let pushed = docker_fake.calls().into_iter().any(
                |call| matches!(call, DockerCall::Push(tag) if tag.starts_with(&format!("{repository}:"))),
            );
            assert!(pushed, "{repository}");
        }
    }
}

#[tokio::test]
async fn a_set_automation_runtime_is_pushed_to_the_automation_repository_with_its_set_in_the_tag() {
    let root = TempDir::new();
    let instance = Instance::start(root.0.join("server")).await;
    let set = root.0.join("set");
    write(
        &set,
        "narsor-set.yaml",
        "name: Team tools\ncomponents: [components/lint]\n\
         runtimes: {automation: runtime/automations.yaml}\n",
    );
    write(
        &set,
        "components/lint/component.yaml",
        "install: install.sh\nversion: version.sh\n",
    );
    write(&set, "components/lint/install.sh", "install lint\n");
    write(&set, "components/lint/version.sh", "echo 1\n");
    write(
        &set,
        "runtime/automations.yaml",
        "base: debian:trixie-slim\ncomponents: [lint]\n",
    );
    for args in [
        &["init", "--quiet", "--initial-branch=main"][..],
        &["add", "."],
        &["commit", "--quiet", "-m", "set"],
    ] {
        let status = Command::new("git")
            .args(args)
            .current_dir(&set)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.com")
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }
    let docker_fake = Arc::new(FakeDocker::new());
    docker_fake.set_daemon_id("D");
    let settings = EngineSettings {
        engine: None,
        registry: Some("registry.example/team".to_string()),
    };
    let owner = Computer::new(
        root.0.join("a"),
        instance.clone(),
        settings,
        always(&docker_fake),
        no_fetch(),
    );
    owner.fill();
    owner.write(
        "catalog-sets.yaml",
        &format!(
            "sets:\n  team:\n    url: {}\n    file: narsor-set.yaml\n",
            set.display()
        ),
    );
    instance.set_target(Some(ImageCapability::Registry {
        user: ImageUser {
            uid: 1000,
            gid: 1000,
        },
    }));
    let agreed = consents(&owner.overview().await.proposal.unwrap());
    owner
        .client
        .agree(&Selection::default(), &agreed)
        .await
        .unwrap();
    let checked = owner.client.check(Prompts::Never).await.unwrap();
    assert_eq!(checked.problems, []);
    owner.is_approved().await;

    let images = instance.active().await.content.images;
    let TaskImageReference::Registry { reference } =
        &images[&"team/automation".parse().unwrap()].image
    else {
        panic!("not a registry image");
    };
    let parsed = ImageReference::parse(reference).unwrap();
    assert_eq!(
        parsed.repository,
        "registry.example/team/narsor-automation-image"
    );
    let tag = parsed.tag.unwrap();
    assert!(tag.starts_with("team-"), "{reference}");
    assert!(!tag.contains("automation"), "{reference}");
    assert!(parsed.digest.is_some(), "{reference}");
}

#[tokio::test]
async fn a_runtime_without_components_is_its_base_image_and_needs_no_build_or_registry() {
    let root = TempDir::new();
    let instance = Instance::start(root.0.join("server")).await;
    let user = ImageUser {
        uid: 1000,
        gid: 1000,
    };
    instance.set_target(Some(ImageCapability::Registry { user }));
    let docker_fake = Arc::new(FakeDocker::new());
    let owner = Computer::with_docker(root.0.join("a"), instance.clone(), &docker_fake);
    owner.write("runtime/runtime-runner.yaml", "base: debian:trixie-slim\n");

    let why = owner.failure().await;
    assert!(why.contains("its digest cannot be read"), "{why}");

    let digest = format!("sha256:{}", "a".repeat(64));
    docker_fake.set_registry_digest("debian:trixie-slim", Some(&digest));
    owner.is_approved().await;
    assert_eq!(docker_fake.builds(), []);
    let images = instance.active().await.content.images;
    let reference = format!("debian@{digest}");
    assert_eq!(
        images[&RuntimeKind::Runner.into()].image,
        TaskImageReference::Registry { reference }
    );
}

#[tokio::test]
async fn a_check_runs_only_scripts_the_owner_agreed_to_on_this_computer() {
    let root = TempDir::new();
    let instance = Instance::start(root.0.join("server")).await;
    let docker_fake = Arc::new(FakeDocker::new());
    let base = |digit: &str| format!("sha256:{}", digit.repeat(64));
    docker_fake.set_registry_digest("debian:trixie-slim", Some(&base("a")));
    let owner = Computer::with_docker(root.0.join("a"), instance.clone(), &docker_fake);
    owner.fill();
    owner.is_approved().await;
    let runs = owner.script_runs();

    let checked = owner.client.check(Prompts::Never).await.unwrap();
    assert_eq!(checked.problems, []);
    let upstream = owner.overview().await.proposal.unwrap().upstream;
    assert!(upstream
        .iter()
        .all(|it| it.changes.is_empty() && it.unread.is_empty()));

    owner.publish_upstream("2");
    docker_fake.set_registry_digest("debian:trixie-slim", Some(&base("b")));
    owner.client.check(Prompts::Never).await.unwrap();
    assert_eq!(owner.script_runs(), runs + 4);
    let upstream = owner.overview().await.proposal.unwrap().upstream;
    let changes: Vec<_> = upstream[0].changes.iter().map(Shown::as_str).collect();
    assert_eq!(
        changes,
        [
            "tool: 1 -> 2",
            "base debian:trixie-slim: sha256:aaaaaaaaaaaa -> sha256:bbbbbbbbbbbb"
        ]
    );

    // The same folder on a computer whose owner agreed to nothing yet.
    let other = Computer::with_docker(root.0.join("b"), instance.clone(), &docker_fake);
    fs::create_dir_all(&other.home).unwrap();
    let copied = Command::new("cp")
        .arg("-a")
        .args([owner.home.join("catalog"), other.home.join("catalog")])
        .status();
    assert!(copied.unwrap().success());
    other.client.check(Prompts::Never).await.unwrap();
    assert_eq!(owner.script_runs(), runs + 4, "no script ran");
    let upstream = other.overview().await.proposal.unwrap().upstream;
    let unread: Vec<_> = upstream[0].unread.iter().map(Shown::as_str).collect();
    let reason = "the version of the component 'tool' cannot be read: its script waits for your \
                  consent";
    assert_eq!(unread, [reason]);
}

#[tokio::test]
async fn a_version_script_that_gives_no_version_is_named_and_proposes_no_change() {
    let root = TempDir::new();
    let instance = Instance::start(root.0.join("server")).await;
    let docker_fake = Arc::new(FakeDocker::new());
    let base = format!("sha256:{}", "a".repeat(64));
    docker_fake.set_registry_digest("debian:trixie-slim", Some(&base));
    let owner = Computer::with_docker(root.0.join("a"), instance, &docker_fake);
    owner.fill();
    owner.is_approved().await;

    let is_unread = |reason: &'static str| {
        let owner = &owner;
        async move {
            owner.client.check(Prompts::Never).await.unwrap();
            let upstream = owner.overview().await.proposal.unwrap().upstream;
            assert_eq!(upstream[0].changes, [], "{reason}");
            let unread: Vec<_> = upstream[0].unread.iter().map(Shown::as_str).collect();
            let line = format!("the version of the component 'tool' cannot be read: {reason}");
            assert_eq!(unread, [line]);
        }
    };
    owner.publish_upstream("2\n3");
    is_unread("its version script printed more than one line").await;
    // The script prints this file, so without it the script exits with 1.
    fs::remove_file(owner.home.join("version")).unwrap();
    is_unread("its version script failed (exit status: 1)").await;
}

#[tokio::test]
async fn a_shutdown_ends_a_fetch_from_a_host_that_does_not_answer() {
    let root = TempDir::new();
    let instance = Instance::start(root.0.join("server")).await;
    let host = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = host.local_addr().unwrap().port();
    let home = root.0.join("a");
    let fetcher: FetcherFor =
        Arc::new(|_, cancel| Arc::new(GitSetFetcher::for_local_tests().cancelled_by(cancel)));
    let settings = EngineSettings::default();
    let connect = always(&Arc::new(FakeDocker::new()));
    let owner = Computer::new(home, instance, settings, connect, fetcher);
    owner.write(
        "catalog-sets.yaml",
        &format!(
            "sets:\n  team:\n    url: https://127.0.0.1:{port}/team.git\n    file: \
             narsor-set.yaml\n"
        ),
    );
    let all = Selection::default();
    let agreed = consents(&owner.overview().await.proposal.unwrap());
    owner.client.agree(&all, &agreed).await.unwrap();

    let client = owner.client.clone();
    let check: tokio::task::JoinHandle<Result<LastCheckView, Error>> =
        tokio::spawn(async move { client.check(Prompts::Never).await });
    let accepted = tokio::time::timeout(LIMIT, host.accept()).await;
    let (mut connection, _) = accepted.expect("git connects").unwrap();
    owner.client.shutdown().await;

    // Git is gone: its end of the connection is closed.
    let mut sent = Vec::new();
    let closed = tokio::time::timeout(LIMIT, connection.read_to_end(&mut sent)).await;
    assert!(closed.is_ok(), "git still runs");
    let stopped = check.await.unwrap().unwrap_err().to_string();
    assert!(stopped.contains("was stopped"), "{stopped}");
    assert_eq!(owner.overview().await.last_check, None);
}

/// Set for [`a_client_in_another_process`]: its home, and the instance.
const CLIENT_HOME: &str = "NARSOR_TEST_CLIENT_HOME";
const CLIENT_API: &str = "NARSOR_TEST_CLIENT_API";
const CLIENT_TOKEN: &str = "NARSOR_TEST_CLIENT_TOKEN";

/// Not a test of its own: the program that the next test ends by a signal.
#[tokio::test]
async fn a_client_in_another_process() {
    let Ok(home) = std::env::var(CLIENT_HOME).map(PathBuf::from) else {
        return;
    };
    let variable = |name| std::env::var(name).unwrap();
    let instance = Instance::at(home.clone(), &variable(CLIENT_API), &variable(CLIENT_TOKEN));
    let settings = EngineSettings::default();
    let connect = program(home.join("docker"));
    let owner = Computer::new(home, Arc::new(instance), settings, connect, no_fetch());
    let mut signals = StopSignals::listen().unwrap();
    let ended = owner.client.until_signal(&mut signals, owner.approve());
    std::process::exit(match ended.await {
        Ok(_) => 0,
        Err(signal) => signal.exit_code(),
    });
}

/// A `docker` whose build hangs, with a helper that ignores `SIGTERM`. It
/// writes the ids of both and its own `NARSOR_*` variables to files.
const HANGING_DOCKER: &str = r#"#!/bin/sh
case "$1" in
  info) echo D ;;
  pull) ;;
  build)
    env | grep '^NARSOR_' > HOME/variables
    (trap '' TERM; exec sleep 300) &
    echo "$$ $!" > HOME/pids.new
    mv HOME/pids.new HOME/pids
    wait ;;
  *) exit 1 ;;
esac
"#;

/// A client in a process of its own that waits for [`HANGING_DOCKER`], and
/// the ids of the engine's program and its helper.
fn hanging_client(owner: &Computer, instance: &Instance) -> (Child, Vec<String>) {
    let home = &owner.home;
    let docker = home.join("docker");
    fs::write(
        &docker,
        HANGING_DOCKER.replace("HOME", home.to_str().unwrap()),
    )
    .unwrap();
    fs::set_permissions(&docker, fs::Permissions::from_mode(0o755)).unwrap();
    let pids = home.join("pids");
    let _ = fs::remove_file(&pids);
    let (url, token) = instance.access();
    let child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "catalogue_images::a_client_in_another_process"])
        .env(CLIENT_HOME, home)
        .env(CLIENT_API, url)
        .env(CLIENT_TOKEN, token)
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    wait_until("the build starts", || pids.exists());
    let pids = fs::read_to_string(pids).unwrap();
    let pids = pids.split_whitespace().map(str::to_string).collect();
    (child, pids)
}

fn kill(signal: libc::c_int, pid: &str) {
    // SAFETY: a plain signal to a process that this test started.
    unsafe { libc::kill(pid.parse().unwrap(), signal) };
}

#[tokio::test(flavor = "multi_thread")]
async fn a_client_that_a_signal_ends_leaves_no_build_and_sends_nothing() {
    let root = TempDir::new();
    let instance = Instance::start(root.0.join("server")).await;
    let docker_fake = Arc::new(FakeDocker::new());
    let owner = Computer::with_docker(root.0.join("a"), instance.clone(), &docker_fake);
    owner.fill();
    let id = owner.overview().await.instance;

    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        let (mut client, pids) = hanging_client(&owner, &instance);
        kill(signal, &client.id().to_string());
        let status = client.wait().unwrap();

        assert_eq!(status.code(), Some(128 + signal));
        assert!(!pids.iter().any(|pid| is_running(pid)), "{signal}");
        assert_eq!(staged(&owner.home, id.as_str()), 0);
        assert!(owner.overview().await.unsent.is_none());
    }
    let variables = fs::read_to_string(owner.home.join("variables")).unwrap();
    assert_eq!(variables, "", "the engine gets no token of the server");

    // Nothing can clean up after SIGKILL: the engine's program ends with the
    // client, and the rest is for the next start.
    let (mut client, pids) = hanging_client(&owner, &instance);
    client.kill().unwrap();
    assert_eq!(client.wait().unwrap().signal(), Some(libc::SIGKILL));
    wait_until("the engine's program ends", || !is_running(&pids[0]));
    kill(libc::SIGKILL, &pids[1]);
    assert!(staged(&owner.home, id.as_str()) > 0);
    assert_eq!(owner.staged().await, 0);
    assert!(owner.overview().await.unsent.is_none());

    owner.is_approved().await;
    assert_eq!(instance.active().await.number, 1, "nothing was sent before");
}
