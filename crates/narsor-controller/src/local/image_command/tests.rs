use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};

use narsor_docker::docker_fake::{FakeDocker, DAEMON_ID};
use narsor_docker::task_image::ScriptError;
use narsor_shared::task_image_state::BuildBlocker;

use super::*;

const BASE: &str = "debian:trixie-slim";

fn digest(byte: &str) -> String {
    format!("sha256:{}", byte.repeat(32))
}

/// A catalogue where both runtimes name the same components, and a state
/// root; removed when dropped.
struct Scratch {
    root: PathBuf,
}

impl Scratch {
    /// Each component is its name and the text of its `component.yaml`.
    fn new(components: &[(&str, &str)]) -> Self {
        let scratch = Self {
            root: std::env::temp_dir()
                .join(format!("narsor-image-command-{}", uuid::Uuid::new_v4())),
        };
        scratch.define(components);
        scratch
    }

    fn define(&self, components: &[(&str, &str)]) {
        let names: Vec<&str> = components.iter().map(|(name, _)| *name).collect();
        for kind in RuntimeKind::ALL {
            self.write(
                &format!("runtime/{}.yaml", kind.definition_name()),
                &format!("base: {BASE}\ncomponents: [{}]\n", names.join(", ")),
            );
        }
        for (name, text) in components {
            let dir = match name.split_once('/') {
                Some((prefix, plain)) => format!("sets/{prefix}/components/{plain}"),
                None => format!("runtime/components/{name}"),
            };
            self.write(&format!("{dir}/component.yaml"), text);
        }
    }

    fn write(&self, path: &str, text: &str) {
        let file = self.root.join("catalog").join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }

    fn sources(&self) -> Sources {
        self.sources_of(RuntimeKind::Runner)
    }

    fn sources_of(&self, kind: RuntimeKind) -> Sources {
        let catalog = self.root.join("catalog");
        Sources {
            kind,
            store: TaskImageStateStore::new(self.root.join("state"), kind),
            definition: CatalogPaths::new(&catalog).runtime_file(kind),
            definition_named: false,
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

const GLAB: (&str, &str) = (
    "glab",
    "install: { inline: echo install }\nversion: { inline: glab --version }\n",
);

const JIRA: (&str, &str) = (
    "jira-api",
    "secrets: [{ name: jira-token, env: JIRA_TOKEN }]\n",
);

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
        target: BuildTarget::default(),
        now: time(now),
    }
}

fn build_request(push: Option<&str>) -> BuildRequest {
    BuildRequest {
        place: match push {
            Some(prefix) => BuildPlace::Registry {
                prefix: Some(prefix.to_string()),
            },
            None => BuildPlace::Local,
        },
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
        &sources.load().unwrap().image,
        BuiltTaskImage {
            image: TaskImageReference::Registry {
                reference: format!("registry.example/team/{IMAGE_NAME}@{}", digest("0c")),
            },
            user: ImageUser { uid: 1, gid: 1 },
            base_digest: Some(digest("0b")),
            versions: BTreeMap::from([("glab".into(), "1.53.0".into())]),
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
    let scratch = Scratch::new(&[GLAB]);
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
    let scratch = Scratch::new(&[GLAB]);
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
    let scratch = Scratch::new(&[GLAB]);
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
    let scratch = Scratch::new(&[GLAB]);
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
    let home = (
        "glab-config",
        "install: { inline: echo install }\n\
         home: [{ from: ~/.config/glab-cli, to: .config/glab-cli }]\n",
    );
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
    for (component, docker, push, message) in cases {
        let scratch = Scratch::new(&[component]);
        let sources = scratch.sources();

        let error = run_build(
            &sources,
            &docker,
            &prints_version,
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

fn prints_version(_: &str) -> Result<String, ScriptError> {
    Ok("1.53.0".into())
}

/// Builds for this computer's Docker and publishes the result.
fn build_and_publish(sources: &Sources, docker: &FakeDocker) -> PublishedTaskImage {
    run_build(
        sources,
        docker,
        &prints_version,
        &build_request(None),
        &mut no_wait,
    )
    .unwrap();
    let state = sources
        .store
        .update(|state| state.last_check = None)
        .unwrap();
    let published = PublishedTaskImage {
        generation: 1,
        published_at: time("2026-12-19T10:00:00Z"),
        record: state.pending_publication.unwrap().record,
    };
    sources
        .store
        .update(|state| state.pending_publication = None)
        .unwrap();
    sources.store.write_baseline(Some(&published)).unwrap();
    published
}

fn pending(sources: &Sources) -> narsor_protocol::controller::TaskImageRecord {
    let state = sources.store.read().unwrap();
    state.pending_publication.expect("a build waits").record
}

/// R15: a change of secrets needs a publication, but no image build, and so
/// no Docker, also with a base named by a tag.
#[test]
fn without_docker_a_new_secret_is_proposed_and_published_with_the_same_image() {
    let scratch = Scratch::new(&[GLAB]);
    let sources = scratch.sources();
    let docker = docker();
    let before = build_and_publish(&sources, &docker).record;
    scratch.define(&[GLAB, JIRA]);
    docker.set_unreachable(true);

    let check = run_check(
        &sources,
        &docker,
        &prints_version,
        &automatic("2026-12-20T10:00:00Z"),
        &mut no_wait,
    )
    .unwrap();
    assert!(check.state.needs_proposal());
    assert!(check.state.needs_no_image_build());
    let warnings = check.state.last_check.unwrap().warnings;
    assert!(
        warnings.iter().any(|w| w.contains("was not checked")),
        "{warnings:?}"
    );

    run_build(
        &sources,
        &docker,
        &prints_version,
        &build_request(None),
        &mut no_wait,
    )
    .unwrap();

    let after = pending(&sources);
    assert_eq!(after.image, before.image);
    assert_eq!(after.base, before.base);
    assert_eq!(after.components[0], before.components[0]);
    assert_eq!(after.components[1].secrets[0].name, "jira-token");
    assert_eq!(docker.builds().len(), 1, "only the first build");
}

/// The published image cannot serve: something in it changed, Docker lost
/// it, or it must be somewhere else.
#[test]
fn an_image_that_changed_or_is_not_in_its_place_is_built() {
    type Change = fn(&Scratch, &FakeDocker, &str);
    let cases: [(&str, Change, Option<&str>); 3] = [
        (
            "changed install script",
            |scratch, _, _| scratch.define(&[(GLAB.0, "install: { inline: echo other }\n")]),
            None,
        ),
        (
            "removed from Docker",
            |_, docker, id| docker.remove_image(id).unwrap(),
            None,
        ),
        (
            "a registry target",
            |_, _, _| {},
            Some("registry.example/team"),
        ),
    ];
    for (case, change, push) in cases {
        let scratch = Scratch::new(&[GLAB]);
        let sources = scratch.sources();
        let docker = docker();
        let published = build_and_publish(&sources, &docker);
        change(&scratch, &docker, published.record.image.as_str().unwrap());

        run_build(
            &sources,
            &docker,
            &prints_version,
            &build_request(push),
            &mut no_wait,
        )
        .unwrap();

        assert_eq!(docker.builds().len(), 2, "{case}");
    }
}

/// The definition names only the component, so a secret that others push
/// into the set needs the owner's consent: a check that a person asked for.
#[test]
fn a_build_gives_a_set_a_new_secret_only_after_a_manual_check() {
    let scratch = Scratch::new(&[]);
    let sources = scratch.sources();
    let docker = docker();
    let check = |mode| {
        let request = CheckRequest {
            mode,
            interval: Some(Duration::ZERO),
            ..automatic("2026-12-20T10:00:00Z")
        };
        run_check(&sources, &docker, &prints_version, &request, &mut no_wait)
            .unwrap()
            .state
    };
    let build = || {
        let request = build_request(None);
        run_build(&sources, &docker, &prints_version, &request, &mut no_wait)
    };
    for (case, secret, shown) in [
        (
            "a first secret",
            "{ name: gitlab-token, env: TEAM_TOKEN }",
            "gitlab-token (env TEAM_TOKEN)",
        ),
        (
            "another secret",
            "{ name: deploy-key, env: TEAM_TOKEN }",
            "deploy-key (env TEAM_TOKEN)",
        ),
        (
            "another delivery",
            "{ name: deploy-key, file: .ssh/key }",
            "deploy-key (file ~/.ssh/key)",
        ),
    ] {
        let component = format!("install: {{ inline: x }}\nsecrets: [{secret}]\n");
        scratch.define(&[("team/glab", &component)]);

        let unattended = check(CheckMode::Automatic);
        assert_eq!(
            unattended.build_blocker(),
            Some(BuildBlocker::SetSecretsNotAccepted),
            "{case}"
        );
        for _ in 0..2 {
            let refused = build().expect_err(case).message;
            for part in ["'team/glab'", shown, "image check --runtime runner --force"] {
                assert!(refused.contains(part), "{case}: {refused}");
            }
        }

        assert_eq!(check(CheckMode::Manual).build_blocker(), None, "{case}");
        build().expect(case);
    }
}

/// R16: an instance without automations sees neither an error nor a
/// proposal, also after it had a definition.
#[test]
fn a_runtime_without_a_definition_and_a_record_is_not_in_use() {
    let scratch = Scratch::new(&[GLAB]);
    let sources = scratch.sources_of(RuntimeKind::Automation);
    let docker = docker();
    let check = |sources: &Sources| {
        let request = automatic("2026-12-20T10:00:00Z");
        run_check(sources, &docker, &prints_version, &request, &mut no_wait)
    };
    assert!(check(&sources).unwrap().state.needs_proposal());
    let text = fs::read_to_string(&sources.definition).unwrap();
    fs::remove_file(&sources.definition).unwrap();

    let unused = check(&sources).unwrap().state;
    assert!(unused.not_defined && !unused.needs_proposal());
    let named = Sources {
        definition_named: true,
        ..sources.clone()
    };
    assert!(check(&named).is_err(), "the user named the missing file");

    fs::write(&sources.definition, text).unwrap();
    let defined = check(&sources).unwrap().state;
    assert!(!defined.not_defined && defined.needs_proposal());

    publish(&sources, 1);
    fs::remove_file(&sources.definition).unwrap();
    let error = check(&sources).expect_err("the published runtime lost its definition");
    assert!(
        error.message.contains("runtime-automation is not defined"),
        "{}",
        error.message
    );
}

/// R13: each runtime has its own last check, waiting build and baseline.
#[test]
fn a_build_for_automations_leaves_the_runner_untouched() {
    let scratch = Scratch::new(&[GLAB]);
    let docker = docker();
    let runner = scratch.sources();
    run_build(
        &runner,
        &docker,
        &prints_version,
        &build_request(None),
        &mut no_wait,
    )
    .unwrap();
    let before = runner.store.read().unwrap();

    let automation = scratch.sources_of(RuntimeKind::Automation);
    scratch.define(&[GLAB, JIRA]);
    run_build(
        &automation,
        &docker,
        &prints_version,
        &build_request(None),
        &mut no_wait,
    )
    .unwrap();

    assert_eq!(runner.store.read().unwrap(), before);
    assert_eq!(pending(&automation).components.len(), 2);
}

/// The tag keeps an image from the cleanup of the registry or of Docker, so
/// the build of one runtime must not take the tag of the other.
#[test]
fn equal_definitions_of_both_runtimes_get_two_tags() {
    let scratch = Scratch::new(&[GLAB]);
    let docker = docker();

    for kind in RuntimeKind::ALL {
        run_build(
            &scratch.sources_of(kind),
            &docker,
            &prints_version,
            &build_request(None),
            &mut no_wait,
        )
        .unwrap();
    }

    let builds = docker.builds();
    let [runner, automation] = builds.as_slice() else {
        panic!("{builds:?}");
    };
    assert_ne!(runner.tag, automation.tag);
}

/// AE7: also a check inside its interval says what to do.
#[test]
fn an_old_runtime_yaml_stops_check_and_build_before_anything_is_written() {
    let scratch = Scratch::new(&[GLAB]);
    scratch.write("runtime/runtime.yaml", "task_image: { base: debian }\n");
    let sources = scratch.sources();
    let docker = docker();

    let build = run_build(
        &sources,
        &docker,
        &prints_version,
        &build_request(None),
        &mut no_wait,
    )
    .unwrap_err();
    let check = run_check(
        &sources,
        &docker,
        &prints_version,
        &automatic("2026-12-20T10:00:00Z"),
        &mut no_wait,
    )
    .unwrap_err();

    assert_eq!(check.code, EXIT_OLD_RUNTIME);
    for error in [build, check] {
        assert!(
            error.message.contains("components/<name>/component.yaml"),
            "{}",
            error.message
        );
    }
    assert!(docker.calls().is_empty());
    assert!(!sources.store.paths().dir().exists());
}

/// Host files need an image that is local to this Docker, also when no
/// component installs anything.
#[test]
fn a_local_runtime_with_only_host_files_gets_a_local_image() {
    let scratch = Scratch::new(&[(
        "claude",
        "secrets: [{ name: t, env: T }]\nhome: [{ from: ~/.claude/skills, to: .claude/skills }]\n",
    )]);
    let sources = scratch.sources();
    let docker = docker();

    run_build(
        &sources,
        &docker,
        &prints_version,
        &build_request(None),
        &mut no_wait,
    )
    .unwrap();

    assert!(matches!(
        pending(&sources).image,
        TaskImageReference::Local { .. }
    ));
}
