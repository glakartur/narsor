use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};

use narsor_docker::docker_fake::{FakeDocker, DAEMON_ID};
use narsor_docker::task_image::ScriptError;

use super::*;

const BASE: &str = "debian:trixie-slim";

fn digest(byte: &str) -> String {
    format!("sha256:{}", byte.repeat(32))
}

/// A catalogue with one `runtime.yaml` and a state root, removed when
/// dropped.
struct Scratch {
    root: PathBuf,
}

impl Scratch {
    /// `components` is the YAML list of the task image's components.
    fn new(components: &str) -> Self {
        let root =
            std::env::temp_dir().join(format!("narsor-image-command-{}", uuid::Uuid::new_v4()));
        let runtime = root.join("catalog").join("runtime");
        fs::create_dir_all(&runtime).unwrap();
        fs::write(
            runtime.join("runtime.yaml"),
            format!("task_image:\n  base: {BASE}\n  components:\n{components}"),
        )
        .unwrap();
        Self { root }
    }

    fn sources(&self) -> Sources {
        let catalog = self.root.join("catalog");
        Sources {
            store: TaskImageStateStore::new(self.root.join("state")),
            runtime: catalog.join("runtime").join("runtime.yaml"),
            narsor_cli: self.root.join("narsor-cli"),
            catalog,
            baseline: None,
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

const GLAB: &str = "    - name: glab\n      install: { inline: \"echo install\" }\n      version: { inline: \"glab --version\" }\n";

fn docker() -> FakeDocker {
    let docker = FakeDocker::new();
    docker.set_registry_digest(BASE, Some(&digest("0b")));
    docker
}

fn time(text: &str) -> DateTime<Utc> {
    text.parse().unwrap()
}

fn automatic(now: &str) -> CheckRequest {
    CheckRequest {
        mode: CheckMode::Automatic,
        interval: Some(Duration::from_secs(24 * 60 * 60)),
        now: time(now),
    }
}

fn build_request(push: Option<&str>) -> BuildRequest {
    BuildRequest {
        push: push.map(str::to_string),
        user: ImageUser {
            uid: 1234,
            gid: 2345,
        },
        controller_id: "controller-a".into(),
        now: time("2026-12-19T10:00:00Z"),
    }
}

fn no_wait() {}

/// The baseline of `sources` at `generation`: a record of its definition.
fn publish(sources: &Sources, generation: u64) {
    let record = published_record(
        &sources.definition().unwrap().image,
        BuiltTaskImage {
            image: TaskImageReference::Registry {
                reference: format!("registry.example/team/{IMAGE_NAME}@{}", digest("0c")),
            },
            user: ImageUser { uid: 1, gid: 1 },
            base_digest: Some(digest("0b")),
            versions: BTreeMap::from([("glab".into(), "1.53.0".into())]),
            tools: BTreeMap::new(),
        },
    );
    let published = PublishedTaskImage {
        generation,
        published_at: time("2026-12-01T00:00:00Z"),
        record,
    };
    sources.store.write_baseline(Some(&published)).unwrap();
}

#[test]
fn a_check_runs_once_per_interval_unless_manual_or_the_record_changed() {
    let scratch = Scratch::new(GLAB);
    let sources = scratch.sources();
    let docker = docker();
    let runs = AtomicUsize::new(0);
    let run_script = |_: &str| -> Result<String, ScriptError> {
        runs.fetch_add(1, Ordering::SeqCst);
        Ok("1.53.0".into())
    };
    let check_at = |request: CheckRequest| {
        run_check(&sources, &docker, &run_script, &request, &mut no_wait).unwrap()
    };

    let first = check_at(automatic("2026-12-19T08:00:00Z"));
    assert!(first.checked);
    let check = first.state.last_check.as_ref().unwrap();
    assert_eq!(check.checked_at, time("2026-12-19T08:00:00Z"));
    assert!(check.findings.contains(&Finding::NotPublished));
    assert!(first.state.needs_proposal());
    assert_eq!(
        sources.store.read().unwrap(),
        first.state,
        "the result is in the state file"
    );

    let inside = check_at(automatic("2026-12-19T09:00:00Z"));
    assert!(
        !inside.checked,
        "the last check is younger than the interval"
    );
    assert_eq!(runs.load(Ordering::SeqCst), 1);

    let manual = check_at(CheckRequest {
        mode: CheckMode::Manual,
        ..automatic("2026-12-19T09:30:00Z")
    });
    assert!(manual.checked);
    assert_eq!(runs.load(Ordering::SeqCst), 2);

    publish(&sources, 1);
    let published = check_at(automatic("2026-12-19T09:40:00Z"));
    assert!(
        published.checked,
        "a record was published since the last check"
    );
    assert!(!published.state.needs_proposal(), "{:?}", published.state);
    assert!(
        !check_at(automatic("2026-12-19T09:50:00Z")).checked,
        "same record, fresh check"
    );

    publish(&sources, 2);
    let republished = check_at(automatic("2026-12-19T10:00:00Z"));
    assert!(republished.checked, "a new generation");
    assert_eq!(
        republished.state.last_check.unwrap().baseline_generation,
        Some(2)
    );
}

/// AE5: a second check waits for the first and then reads its result
/// instead of running the scripts again.
#[test]
fn a_parallel_check_waits_for_the_running_one_and_reads_its_result() {
    let scratch = Scratch::new(GLAB);
    let sources = scratch.sources();
    let docker = docker();
    let runs = Arc::new(AtomicUsize::new(0));
    let (started, script_started) = mpsc::channel::<()>();
    let (release, released) = mpsc::channel::<()>();
    let released = Mutex::new(released);
    let (waits, second_waits) = mpsc::channel::<()>();

    std::thread::scope(|scope| {
        let first = scope.spawn(|| {
            let run_script = |_: &str| -> Result<String, ScriptError> {
                runs.fetch_add(1, Ordering::SeqCst);
                started.send(()).unwrap();
                released.lock().unwrap().recv().unwrap();
                Ok("1.53.0".into())
            };
            run_check(
                &sources,
                &docker,
                &run_script,
                &automatic("2026-12-19T08:00:00Z"),
                &mut no_wait,
            )
            .unwrap()
        });
        script_started.recv().unwrap();

        let second = scope.spawn(|| {
            let run_script = |_: &str| -> Result<String, ScriptError> {
                runs.fetch_add(1, Ordering::SeqCst);
                Ok("1.53.0".into())
            };
            let mut waiting = || waits.send(()).unwrap();
            run_check(
                &sources,
                &docker,
                &run_script,
                &automatic("2026-12-19T08:00:01Z"),
                &mut waiting,
            )
            .unwrap()
        });
        second_waits.recv().unwrap();
        release.send(()).unwrap();

        let first = first.join().unwrap();
        let second = second.join().unwrap();
        assert!(first.checked);
        assert!(!second.checked);
        assert_eq!(
            second.state, first.state,
            "the second sees the fresh result"
        );
    });
    assert_eq!(runs.load(Ordering::SeqCst), 1, "no second script run");
}

#[test]
fn a_local_build_records_the_image_id_and_the_daemon_waiting_for_publication() {
    let scratch = Scratch::new(GLAB);
    let sources = scratch.sources();
    let docker = docker();
    let run_script = |_: &str| -> Result<String, ScriptError> { Ok("1.53.0".into()) };

    let built = run_build(
        &sources,
        &docker,
        &run_script,
        &build_request(None),
        &mut no_wait,
    )
    .unwrap();

    assert!(!built.pushed);
    let state = sources.store.read().unwrap();
    let pending = state
        .pending_publication
        .as_ref()
        .expect("a build waiting for publication");
    assert_eq!(pending.baseline_generation, None);
    assert_eq!(
        pending.record.image,
        TaskImageReference::Local {
            id: built.image.clone(),
            daemon_id: DAEMON_ID.into(),
        }
    );
    assert_eq!(
        pending.record.components[0].version.as_deref(),
        Some("1.53.0")
    );
    assert_eq!(pending.record.base.digest, Some(digest("0b")));
    assert_eq!(
        state.build_user,
        Some(ImageUser {
            uid: 1234,
            gid: 2345
        })
    );
    assert_eq!(state.registry_prefix, None);
    assert!(!state.needs_proposal(), "the build answers the last check");
    let labels = &docker.builds()[0].labels;
    assert_eq!(labels[CONTROLLER_LABEL], "controller-a");
    assert_eq!(labels[DEFINITION_LABEL], pending.record.definition_hash);
}

#[test]
fn a_pushed_build_records_the_prefix_and_the_digest_and_adds_the_task_user() {
    let scratch = Scratch::new(GLAB);
    let mut sources = scratch.sources();
    let baseline = scratch.root.join("baseline.json");
    fs::write(&baseline, "null").unwrap();
    sources.baseline = Some(baseline);
    let docker = docker();
    let dockerfile = Arc::new(Mutex::new(String::new()));
    let seen = Arc::clone(&dockerfile);
    docker.on_build(move |request| {
        *seen.lock().unwrap() = fs::read_to_string(request.context.join("Dockerfile")).unwrap();
    });
    let run_script = |_: &str| -> Result<String, ScriptError> { Ok("1.53.0".into()) };

    let built = run_build(
        &sources,
        &docker,
        &run_script,
        &build_request(Some("registry.example/team")),
        &mut no_wait,
    )
    .unwrap();

    assert!(built.pushed);
    assert!(
        built
            .image
            .starts_with("registry.example/team/narsor-task-image@sha256:"),
        "{}",
        built.image
    );
    let state = sources.store.read().unwrap();
    assert_eq!(
        state.registry_prefix.as_deref(),
        Some("registry.example/team")
    );
    assert_eq!(
        state.pending_publication.unwrap().record.image,
        TaskImageReference::Registry {
            reference: built.image
        }
    );
    assert!(
        dockerfile.lock().unwrap().contains("narsor:x:1234:2345:"),
        "the image has a passwd entry for --user:\n{}",
        dockerfile.lock().unwrap()
    );
}

#[test]
fn a_build_is_refused_without_docker_or_with_home_files_for_a_registry() {
    let home = "    - name: glab-config\n      install: { inline: \"echo install\" }\n      home: [{ from: ~/.config/glab-cli, to: .config/glab-cli }]\n";
    let no_docker = docker();
    no_docker.set_not_installed();
    let cases = [
        (GLAB, no_docker, None, "Docker is not available"),
        (
            home,
            docker(),
            Some("registry.example/team"),
            "component 'glab-config'",
        ),
    ];
    for (components, docker, push, message) in cases {
        let scratch = Scratch::new(components);
        let sources = scratch.sources();
        let run_script = |_: &str| -> Result<String, ScriptError> { Ok("1.53.0".into()) };

        let error = run_build(
            &sources,
            &docker,
            &run_script,
            &build_request(push),
            &mut no_wait,
        )
        .expect_err("the build is refused");

        assert_eq!(error.code, 1, "{}", error.message);
        assert!(error.message.contains(message), "{}", error.message);
        assert!(docker.builds().is_empty());
        assert_eq!(sources.store.read().unwrap().pending_publication, None);
    }
}
