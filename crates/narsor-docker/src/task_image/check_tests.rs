//! The task image check against the published record (KTD9, KTD11).

use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::process::ExitStatusExt as _;
use std::process::ExitStatus;
use std::time::Duration;

use narsor_model::domain::task_image_record::record_problems;
use narsor_model::domain::{
    ComponentSecret, ImageSpec, SecretDelivery, TaskImage, TaskImageComponent,
};
use narsor_protocol::controller::{ImageUser, TaskImageRecord, TaskImageReference};
use narsor_shared::task_image_state::{Finding, LastCheck, TaskImageState};

use super::*;
use crate::docker_fake::{DockerCall, FakeDocker, DAEMON_ID};

const BASE: &str = "debian:trixie-slim";

fn digest(fill: char) -> String {
    format!("sha256:{}", fill.to_string().repeat(64))
}

fn component(name: &str) -> TaskImageComponent {
    TaskImageComponent {
        name: name.into(),
        install: Some(format!("install {name}\n")),
        version: Some(format!("version {name}")),
        secrets: Vec::new(),
        home: Vec::new(),
    }
}

fn image(components: Vec<TaskImageComponent>) -> TaskImage {
    TaskImage {
        base: ImageSpec::pinned(BASE),
        components,
        secrets: Vec::new(),
    }
}

/// The record a build of `image` with `versions` on the base digest `a…`
/// publishes.
fn published(image: &TaskImage, versions: &[(&str, &str)]) -> TaskImageRecord {
    published_record(
        image,
        BuiltTaskImage {
            image: TaskImageReference::Local {
                id: digest('e'),
                daemon_id: DAEMON_ID.into(),
            },
            user: ImageUser {
                uid: 1000,
                gid: 1000,
            },
            base_digest: Some(digest('a')),
            versions: versions
                .iter()
                .map(|(name, version)| (name.to_string(), version.to_string()))
                .collect(),
        },
    )
}

/// A Docker whose base tag still points to the published digest.
fn docker() -> FakeDocker {
    let docker = FakeDocker::new();
    docker.set_registry_digest(BASE, Some(&digest('a')));
    docker
}

/// Each `version <name>` script prints the version given for `<name>`;
/// any other script fails as if it exited with 1.
fn scripts(versions: &[(&str, &str)]) -> impl Fn(&str) -> Result<String, ScriptError> {
    let versions: BTreeMap<String, String> = versions
        .iter()
        .map(|(name, version)| (format!("version {name}"), version.to_string()))
        .collect();
    move |script| {
        versions
            .get(script)
            .cloned()
            .ok_or(ScriptError::Exited(ExitStatus::from_raw(256)))
    }
}

struct Check<'a> {
    image: &'a TaskImage,
    baseline: Option<&'a TaskImageRecord>,
    set_components: BTreeSet<String>,
    accepted: BTreeSet<String>,
    mode: CheckMode,
}

impl<'a> Check<'a> {
    fn new(image: &'a TaskImage, baseline: Option<&'a TaskImageRecord>) -> Self {
        Self {
            image,
            baseline,
            set_components: BTreeSet::new(),
            accepted: BTreeSet::new(),
            mode: CheckMode::Automatic,
        }
    }

    fn run(&self, docker: &FakeDocker, run_script: ScriptRunner<'_>) -> CheckOutcome {
        check(
            CheckInput {
                image: self.image,
                set_components: &self.set_components,
                baseline: self.baseline,
                mode: self.mode,
                accepted_set_scripts: &self.accepted,
            },
            docker,
            &docker.check_available(),
            run_script,
        )
    }
}

#[test]
fn an_unchanged_image_has_no_findings_and_its_record_is_valid() {
    let image = image(vec![component("glab"), component("uv")]);
    let record = published(&image, &[("glab", "1.52.0"), ("uv", "0.9")]);

    let outcome = Check::new(&image, Some(&record))
        .run(&docker(), &scripts(&[("glab", " 1.52.0\n"), ("uv", "0.9")]));

    assert_eq!(record_problems(&record), Vec::<String>::new());
    assert_eq!(outcome.findings, []);
    assert_eq!(outcome.base_digest, Some(digest('a')));
}

/// AE1: a new version is a change from the published one.
#[test]
fn a_new_version_output_is_a_component_change() {
    let image = image(vec![component("glab"), component("uv")]);
    let record = published(&image, &[("glab", "1.52.0"), ("uv", "0.9")]);

    let outcome = Check::new(&image, Some(&record))
        .run(&docker(), &scripts(&[("glab", "1.53.0"), ("uv", "0.9")]));

    assert_eq!(
        outcome.findings,
        [Finding::ComponentChanged {
            component: "glab".into(),
            from: Some("1.52.0".into()),
            to: "1.53.0".into(),
        }]
    );
    assert_eq!(outcome.versions["glab"], "1.53.0");
}

/// AE3 and R10: a script that fails, runs too long or prints more than one
/// line makes the version unknown, which proposes nothing.
#[test]
fn a_failing_or_slow_version_script_makes_the_version_unknown_without_a_proposal() {
    let image = image(vec![component("claude-code")]);
    let record = published(&image, &[("claude-code", "2.1.0")]);
    let failing = scripts(&[]);
    let multi_line = scripts(&[("claude-code", "2.1.0\nwarning: deprecated")]);
    let slow = |_: &str| run_version_script("sleep 5", Duration::from_millis(200), 64);
    let runners: [(&str, ScriptRunner<'_>); 3] = [
        ("failed", &failing),
        ("more than one line", &multi_line),
        ("did not end within", &slow),
    ];

    for (why, runner) in runners {
        let outcome = Check::new(&image, Some(&record)).run(&docker(), runner);

        let [Finding::ComponentUnknown { component, warning }] = outcome.findings.as_slice() else {
            panic!("{why}: {:?}", outcome.findings);
        };
        assert_eq!(component, "claude-code");
        assert!(
            warning.contains("'claude-code'") && warning.contains(why),
            "{why}: {warning}"
        );
        let state = TaskImageState {
            last_check: Some(LastCheck {
                checked_at: chrono::Utc::now(),
                baseline_generation: Some(1),
                findings: outcome.findings,
                warnings: outcome.warnings,
                needs_no_image_build: false,
            }),
            ..TaskImageState::default()
        };
        assert!(!state.needs_proposal(), "{why}");
    }
}

/// AE4 and R11: without Docker the versions are still checked; the base is
/// skipped, which tells the frontends that Docker is not available.
#[test]
fn without_docker_the_versions_are_checked_and_the_base_is_skipped() {
    let image = image(vec![component("glab")]);
    let record = published(&image, &[("glab", "1.52.0")]);
    let docker = docker();
    docker.set_unreachable(true);

    let outcome = Check::new(&image, Some(&record)).run(&docker, &scripts(&[("glab", "1.53.0")]));

    assert_eq!(
        outcome.findings,
        [
            Finding::BaseSkipped,
            Finding::ComponentChanged {
                component: "glab".into(),
                from: Some("1.52.0".into()),
                to: "1.53.0".into(),
            },
        ]
    );
    assert!(
        outcome
            .warnings
            .iter()
            .any(|warning| warning.contains("Docker is not available")),
        "{:?}",
        outcome.warnings
    );
}

/// R8 and AE7: a moved base tag is a new base digest; for a ready image (no
/// components) it is a new version to publish. A base named by digest is
/// never looked up.
#[test]
fn a_moved_base_tag_is_a_new_digest_or_for_a_ready_image_a_new_version() {
    let with_components = image(vec![component("glab")]);
    let ready = image(Vec::new());
    let cases = [
        (
            &with_components,
            Finding::BaseNewDigest {
                reference: BASE.into(),
                from: Some(digest('a')),
                to: digest('b'),
            },
        ),
        (
            &ready,
            Finding::PublishNewVersion {
                reference: BASE.into(),
                from: Some(digest('a')),
                to: digest('b'),
            },
        ),
    ];
    for (image, expected) in cases {
        let record = published(image, &[("glab", "1.52.0")]);
        let docker = FakeDocker::new();
        docker.set_registry_digest(BASE, Some(&digest('b')));

        let outcome =
            Check::new(image, Some(&record)).run(&docker, &scripts(&[("glab", "1.52.0")]));

        assert_eq!(outcome.findings, [expected]);
    }

    let pinned_base = format!("debian@{}", digest('c'));
    let mut pinned = image(Vec::new());
    pinned.base = ImageSpec::pinned(&pinned_base);
    let record = published(&pinned, &[]);
    let docker = FakeDocker::new();

    let outcome = Check::new(&pinned, Some(&record)).run(&docker, &scripts(&[]));

    assert_eq!(outcome.findings, []);
    assert_eq!(outcome.base_digest, Some(digest('c')));
    assert!(!docker
        .calls()
        .iter()
        .any(|call| matches!(call, DockerCall::RegistryDigest(_))));
}

#[test]
fn a_changed_install_script_with_the_same_version_is_a_script_change() {
    let published_image = image(vec![component("glab")]);
    let record = published(&published_image, &[("glab", "1.52.0")]);
    let mut current = published_image.clone();
    current.components[0].install = Some("install glab --with-extras\n".into());

    let outcome =
        Check::new(&current, Some(&record)).run(&docker(), &scripts(&[("glab", "1.52.0")]));

    assert_eq!(
        outcome.findings,
        [Finding::ScriptChanged {
            component: "glab".into()
        }]
    );
}

#[test]
fn an_added_component_is_a_definition_change_with_its_version() {
    let published_image = image(vec![component("glab")]);
    let record = published(&published_image, &[("glab", "1.52.0")]);
    let current = image(vec![component("glab"), component("uv")]);

    let outcome = Check::new(&current, Some(&record))
        .run(&docker(), &scripts(&[("glab", "1.52.0"), ("uv", "0.9")]));

    assert_eq!(
        outcome.findings,
        [
            Finding::DefinitionChanged,
            Finding::ComponentChanged {
                component: "uv".into(),
                from: None,
                to: "0.9".into(),
            },
        ]
    );
}

/// KTD11: an automatic check does not run a changed catalog set script; a
/// manual check runs it and accepts its hash.
#[test]
fn an_automatic_check_does_not_run_an_unaccepted_set_script_and_a_manual_one_accepts_it() {
    let published_image = image(vec![component("team/glab")]);
    let record = published(&published_image, &[("team/glab", "1.52.0")]);
    let mut current = published_image.clone();
    current.components[0].version = Some("version glab --from-set".into());
    let hash = version_script_hash("version glab --from-set");
    let ran = std::sync::Mutex::new(Vec::new());
    let runner = |script: &str| {
        ran.lock().unwrap().push(script.to_string());
        Ok("1.53.0".to_string())
    };
    let mut automatic = Check::new(&current, Some(&record));
    automatic.set_components = BTreeSet::from(["team/glab".to_string()]);

    let outcome = automatic.run(&docker(), &runner);

    assert_eq!(
        outcome.findings,
        [Finding::ScriptNotAccepted {
            component: "team/glab".into(),
            script_hash: hash.clone(),
        }]
    );
    assert!(ran.lock().unwrap().is_empty(), "the set script ran");
    assert!(outcome.newly_accepted.is_empty());

    let manual = Check {
        mode: CheckMode::Manual,
        ..automatic
    };
    let outcome = manual.run(&docker(), &runner);

    assert_eq!(
        outcome.findings,
        [
            Finding::ScriptChanged {
                component: "team/glab".into()
            },
            Finding::ComponentChanged {
                component: "team/glab".into(),
                from: Some("1.52.0".into()),
                to: "1.53.0".into(),
            },
        ]
    );
    assert_eq!(outcome.newly_accepted, BTreeSet::from([hash.clone()]));

    let accepted = Check {
        mode: CheckMode::Automatic,
        accepted: BTreeSet::from([hash]),
        ..manual
    };
    let outcome = accepted.run(&docker(), &runner);

    assert!(outcome
        .findings
        .iter()
        .all(|finding| !matches!(finding, Finding::ScriptNotAccepted { .. })));
    assert_eq!(ran.lock().unwrap().len(), 2, "an accepted set script runs");
}

#[test]
fn without_a_published_record_everything_is_new() {
    let image = image(vec![component("glab"), component("uv")]);

    let outcome =
        Check::new(&image, None).run(&docker(), &scripts(&[("glab", "1.52.0"), ("uv", "0.9")]));

    assert_eq!(
        outcome.findings,
        [
            Finding::NotPublished,
            Finding::ComponentChanged {
                component: "glab".into(),
                from: None,
                to: "1.52.0".into(),
            },
            Finding::ComponentChanged {
                component: "uv".into(),
                from: None,
                to: "0.9".into(),
            },
        ]
    );
    assert_eq!(outcome.base_digest, Some(digest('a')));
}

/// A component with only the secret `name`, delivered as `env`.
fn secret_only(component: &str, name: &str, env: &str) -> TaskImageComponent {
    TaskImageComponent {
        name: component.into(),
        install: None,
        version: None,
        secrets: vec![ComponentSecret {
            name: name.into(),
            delivery: SecretDelivery::Env(env.into()),
        }],
        home: Vec::new(),
    }
}

fn env_secret(name: &str, env: &str) -> TaskImageSecret {
    TaskImageSecret {
        name: name.into(),
        env: Some(env.into()),
        file: None,
    }
}

/// The owner reads from the check which secrets a publication gives and
/// takes away.
#[test]
fn changed_secrets_are_reported_by_component() {
    let before = image(vec![
        component("glab"),
        secret_only("jira", "jira-token", "JIRA_TOKEN"),
        secret_only("gone", "old-token", "OLD_TOKEN"),
    ]);
    let record = published(&before, &[("glab", "1.52.0")]);
    let now = image(vec![
        component("glab"),
        secret_only("jira", "jira-token", "JIRA_API_TOKEN"),
    ]);

    let outcome = Check::new(&now, Some(&record)).run(&docker(), &scripts(&[("glab", "1.52.0")]));

    assert_eq!(
        outcome.findings,
        [
            Finding::DefinitionChanged,
            Finding::SecretsChanged {
                component: "jira".into(),
                added: vec![env_secret("jira-token", "JIRA_API_TOKEN")],
                removed: vec![env_secret("jira-token", "JIRA_TOKEN")],
            },
            Finding::SecretsChanged {
                component: "gone".into(),
                added: Vec::new(),
                removed: vec![env_secret("old-token", "OLD_TOKEN")],
            },
        ]
    );
}

/// R15: a build keeps the published image exactly when it would make the
/// same image for the same place.
#[test]
fn the_published_image_is_kept_only_for_the_same_content_and_place() {
    let base = image(vec![component("glab"), component("uv")]);
    let registry = |prefix: &str| {
        Some(BuildPlace::Registry {
            prefix: Some(prefix.into()),
        })
    };
    let docker = docker();
    let local_id = docker.add_image("task:1", BTreeMap::new());
    let local = TaskImageReference::Local {
        id: local_id,
        daemon_id: DAEMON_ID.into(),
    };
    let missing = TaskImageReference::Local {
        id: digest('e'),
        daemon_id: DAEMON_ID.into(),
    };
    let mut other_daemon = local.clone();
    if let TaskImageReference::Local { daemon_id, .. } = &mut other_daemon {
        *daemon_id = "OTHER".into();
    }
    let pushed = TaskImageReference::Registry {
        reference: format!("r.example/team/narsor-task-image@{}", digest('f')),
    };
    let mut with_secret = base.clone();
    with_secret
        .components
        .insert(1, secret_only("jira", "jira-token", "JIRA_TOKEN"));
    let mut reordered = base.clone();
    reordered.components.reverse();
    let mut script = base.clone();
    script.components[0].install = Some("other\n".into());
    let mut fewer = base.clone();
    fewer.components.pop();
    let same = ("1.52.0", 'a', 1000);
    let cases = [
        ("same", &base, same, &local, Some(BuildPlace::Local), true),
        ("no target", &base, same, &local, None, true),
        (
            "only a secret",
            &with_secret,
            same,
            &local,
            Some(BuildPlace::Local),
            true,
        ),
        (
            "order",
            &reordered,
            same,
            &local,
            Some(BuildPlace::Local),
            false,
        ),
        (
            "script",
            &script,
            same,
            &local,
            Some(BuildPlace::Local),
            false,
        ),
        (
            "component gone",
            &fewer,
            same,
            &local,
            Some(BuildPlace::Local),
            false,
        ),
        (
            "version",
            &base,
            ("1.53.0", 'a', 1000),
            &local,
            Some(BuildPlace::Local),
            false,
        ),
        (
            "base digest",
            &base,
            ("1.52.0", 'b', 1000),
            &local,
            Some(BuildPlace::Local),
            false,
        ),
        (
            "user",
            &base,
            ("1.52.0", 'a', 1001),
            &local,
            Some(BuildPlace::Local),
            false,
        ),
        (
            "removed from Docker",
            &base,
            same,
            &missing,
            Some(BuildPlace::Local),
            false,
        ),
        (
            "other daemon",
            &base,
            same,
            &other_daemon,
            Some(BuildPlace::Local),
            false,
        ),
        (
            "local for a registry",
            &base,
            same,
            &local,
            registry("r.example/team"),
            false,
        ),
        (
            "same prefix",
            &base,
            same,
            &pushed,
            registry("r.example/team"),
            true,
        ),
        (
            "other prefix",
            &base,
            same,
            &pushed,
            registry("r.example/te"),
            false,
        ),
        (
            "registry for local",
            &base,
            same,
            &pushed,
            Some(BuildPlace::Local),
            false,
        ),
        (
            "unknown prefix",
            &base,
            same,
            &pushed,
            Some(BuildPlace::Registry { prefix: None }),
            true,
        ),
    ];
    for (case, definition, (glab, base_digest, uid), reference, place, kept) in cases {
        let mut record = published(&base, &[("glab", "1.52.0"), ("uv", "0.9")]);
        record.image = reference.clone();
        let outcome = CheckOutcome {
            base_digest: Some(digest(base_digest)),
            versions: BTreeMap::from([
                ("glab".to_string(), glab.to_string()),
                ("uv".to_string(), "0.9".to_string()),
            ]),
            ..CheckOutcome::default()
        };
        let target = BuildTarget {
            place,
            user: Some(ImageUser { uid, gid: 1000 }),
        };

        let reused = reusable_record(
            definition,
            Some(&record),
            &outcome,
            &target,
            &docker,
            &docker.check_available(),
        );

        assert_eq!(reused.is_some(), kept, "{case}");
    }
}

/// An image of an older version still holds the `narsor-cli` that its build
/// copied, so a definition without it is a new image.
#[test]
fn an_image_with_the_removed_narsor_cli_component_is_built_again() {
    let image = image(vec![component("glab")]);
    let mut record = published(&image, &[("glab", "1.52.0")]);
    let mut narsor_cli = record.components[0].clone();
    narsor_cli.name = "narsor-cli".into();
    narsor_cli.version = Some("0.9.0".into());
    narsor_cli.script_hash = hash_of_scripts(None, None);
    record.components.push(narsor_cli);

    let docker = docker();
    docker.set_unreachable(true);
    let reused = reusable_record(
        &image,
        Some(&record),
        &CheckOutcome::default(),
        &BuildTarget::default(),
        &docker,
        &docker.check_available(),
    );

    assert_eq!(reused, None);
}
