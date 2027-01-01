//! The strict check of a complete catalogue before its approval.

use std::fs;
use std::path::{Path, PathBuf};

use narsor_catalog::layout::CatalogSource::{self, Own, Set};
use narsor_catalog::validate::validate;

/// The shipped example with a registered set `team` that brings both
/// runtimes, and a component that has only files and a `start` script;
/// removed on drop.
struct Catalogue(PathBuf);

impl Catalogue {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("narsor-validate-{}", uuid::Uuid::new_v4()));
        copy(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/catalog"),
            &root,
        );
        let catalogue = Self(root);
        for (path, text) in [
            (
                "catalog-sets.yaml",
                "sets:\n  team:\n    url: https://git.example.com/team/catalog.git\n    \
                 file: narsor-set.yaml\n    credentials: [team-git]\n",
            ),
            (
                "repositories/api.yaml",
                "name: API\nprovider: git\nremote: https://git.example.com/api.git\n",
            ),
            ("profiles/default.yaml", "version: 1\n"),
            ("workflows/review.yaml", &workflow("api", "mr-review")),
            (
                "runtime/components/notes/component.yaml",
                "start: start.sh\n",
            ),
            ("runtime/components/notes/start.sh", "cp -r files ~\n"),
            ("runtime/components/notes/files/AGENTS.md", "# Notes\n"),
            (
                "sets/team/set.json",
                &set_json("https://git.example.com/team/catalog.git", None),
            ),
            // Plain names: the set's own items.
            ("sets/team/workflows/review.yaml", &workflow("app", "mr")),
            (
                "sets/team/queues/mr.yaml",
                "automations: [ci-green]\nmode: on_episodes\nschedule: {interval_secs: 600}\n",
            ),
            (
                "sets/team/automations/ci-green/automation.yaml",
                "description: CI\n",
            ),
            ("sets/team/automations/ci-green/check.sh", "exit 0\n"),
            (
                "sets/team/repositories/app.yaml",
                "name: App\nprovider: git\nremote: https://git.example.com/app.git\n\
                 git_credential: team-git\n",
            ),
            (
                "sets/team/components/lint/component.yaml",
                "start: { inline: 'true' }\n",
            ),
            // Plain names: the set's own component, else the local one.
            (
                "sets/team/runtime/runner.yaml",
                "base: debian:trixie-slim\ncomponents: [lint, notes]\n",
            ),
            (
                "sets/team/runtime/automations.yaml",
                "base: debian:trixie-slim\n",
            ),
        ] {
            catalogue.write(path, text);
        }
        let runner = catalogue.0.join("runtime/runtime-runner.yaml");
        let text = fs::read_to_string(&runner).expect("runner runtime");
        fs::write(&runner, format!("{text}  - notes\n  - team/lint\n")).expect("write");
        catalogue
    }

    fn write(&self, relative: &str, text: &str) {
        let path = self.0.join(relative);
        fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        fs::write(path, text).expect("write");
    }
}

impl Drop for Catalogue {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn copy(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("dir");
    for entry in fs::read_dir(from).expect("read the example") {
        let entry = entry.expect("entry");
        let target = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy(&entry.path(), &target);
        } else if entry.path().extension().is_none_or(|end| end != "example") {
            fs::copy(entry.path(), target).expect("copy");
        }
    }
}

/// The metadata of a set copy from `url` at `git_ref`.
fn set_json(url: &str, git_ref: Option<&str>) -> String {
    serde_json::json!({
        "name": "Team",
        "url": url,
        "ref": git_ref,
        "commit": "aaaa1111",
        "fetched_at": "2026-12-19T10:00:00Z",
    })
    .to_string()
}

/// A workflow in `repository` with one gate on `queue`.
fn workflow(repository: &str, queue: &str) -> String {
    format!(
        "schema: v2\nname: review\nversion: 1\nglobals:\n  workspaces:\n    code:\n      \
         repository: {repository}\n      primary: true\nstates:\n  ask:\n    action:\n      \
         type: decision\n      by: human\n      message: m\n      watch:\n        \
         queue: {queue}\n    choices:\n      go: {{ next: done }}\n  done:\n    \
         description: end\nterminal_states:\n  done: completed\n"
    )
}

#[test]
fn a_complete_catalogue_with_a_set_and_a_files_only_component_is_valid() {
    let catalogue = Catalogue::new();

    let problems = validate(&catalogue.0);

    assert!(problems.is_empty(), "{problems:#?}");
}

#[test]
fn a_catalogue_with_a_broken_set_egress_entry_is_refused() {
    let catalogue = Catalogue::new();
    let mut meta: serde_json::Value =
        serde_json::from_str(&set_json("https://git.example.com/team/catalog.git", None)).unwrap();
    meta["egress"] = serde_json::json!([{ "host": "pypi.org", "ports": [0] }]);
    catalogue.write("sets/team/set.json", &meta.to_string());

    let problems = validate(&catalogue.0);

    assert_eq!(problems.len(), 1, "{problems:#?}");
    let problem = &problems[0];
    assert_eq!(problem.file, "sets/team/set.json");
    assert_eq!(problem.source, Set("team".to_string()));
    assert!(problem.reason.contains("port 0"), "{problem:#?}");
}

#[test]
fn each_problem_names_its_file_and_its_source() {
    let team = || Set("team".to_string());
    // The file that is written, its text, where the problem is, and its text.
    let cases: Vec<(&str, String, &str, CatalogSource, &str)> = vec![
        (
            "repositories/api.yaml",
            "name: API\nprovider: git\nremote: https://glpat-0123@git.example.com/api.git\n"
                .to_string(),
            "repositories/api.yaml",
            Own,
            "a password or a token in it",
        ),
        (
            "sets/team/repositories/app.yaml",
            "name: App\nprovider: git\nremote: https://glpat-0123@git.example.com/app.git\n"
                .to_string(),
            "sets/team/repositories/app.yaml",
            team(),
            "a password or a token in it",
        ),
        (
            "catalog-sets.yaml",
            "sets:\n  team:\n    url: https://bot:s3cret@git.example.com/team/catalog.git\n    \
             file: narsor-set.yaml\n    credentials: [team-git]\n"
                .to_string(),
            "catalog-sets.yaml",
            team(),
            "a password or a token in it",
        ),
        (
            "workflows/review.yaml",
            workflow("api", "no-such-queue"),
            "workflows/review.yaml",
            Own,
            "queue 'no-such-queue' is not in the catalogue",
        ),
        (
            "sets/team/workflows/review.yaml",
            workflow("no-such-repository", "mr"),
            "sets/team/workflows/review.yaml",
            team(),
            "repository 'no-such-repository' is not in the catalogue",
        ),
        (
            "sets/team/queues/mr.yaml",
            "automations: [gone]\nmode: always\nschedule: {interval_secs: 600}\n".into(),
            "sets/team/queues/mr.yaml",
            team(),
            "automation 'gone' is not in the catalogue",
        ),
        (
            "workflows/broken.yaml",
            "name: [".into(),
            "workflows/broken.yaml",
            Own,
            "",
        ),
        (
            "repositories/api.yaml",
            "name: API\nprovider: git\nremote: ext::sh -c id\n".into(),
            "repositories/api.yaml",
            Own,
            "ext::",
        ),
        (
            "sets/team/repositories/app.yaml",
            "name: App\nprovider: git\nremote: https://git.example.com/app.git\n\
             git_credential: other\n"
                .into(),
            "sets/team/repositories/app.yaml",
            team(),
            "git_credential 'other'",
        ),
        (
            "profiles/default.yaml",
            "version: 1\ntools: [jq]\n".into(),
            "profiles/default.yaml",
            Own,
            "cannot add tools",
        ),
        (
            "runtime/runtime-automation.yaml",
            "base: debian:trixie-slim\ncomponents: [gone]\n".into(),
            "runtime/runtime-automation.yaml",
            Own,
            "component 'gone'",
        ),
        (
            "sets/team/runtime/runner.yaml",
            "base: debian:trixie-slim\ncomponents: [gone]\n".into(),
            "sets/team/runtime/runner.yaml",
            team(),
            "component 'gone'",
        ),
        (
            "sets/team/runtime/runner.yaml",
            "base: debian:trixie-slim\ncomponents: [other/lint]\n".into(),
            "sets/team/runtime/runner.yaml",
            team(),
            "the prefix is chosen by the instance",
        ),
        (
            "sets/team/runtime/automations.yaml",
            "base: debian:trixie-slim\npackages: [jq]\n".into(),
            "sets/team/runtime/automations.yaml",
            team(),
            "unknown field `packages`",
        ),
        (
            "sets/team/runtime/automations.yaml",
            "base: 'Not An Image!'\n".into(),
            "sets/team/runtime/automations.yaml",
            team(),
            "base:",
        ),
        (
            "runtime/components/notes/component.yaml",
            "start: gone.sh\n".into(),
            "runtime/components/notes/component.yaml",
            Own,
            "'gone.sh' cannot be read",
        ),
        (
            "sets/team/components/lint/component.yaml",
            "start: ../../set.json\n".into(),
            "sets/team/components/lint/component.yaml",
            team(),
            "start: script path",
        ),
        (
            "sets/team/components/lint/component.yaml",
            "start: { inline: 'true' }\nlocal_files: [{ name: agents, to: ../x }]\n".into(),
            "sets/team/components/lint/component.yaml",
            team(),
            "the target '../x' of slot 'agents'",
        ),
        (
            "runtime/components/notes/component.yaml",
            "start: start.sh\nlocal_files: [{ name: agents, to: x }]\n".into(),
            "runtime/components/notes/component.yaml",
            Own,
            "only for a component of a catalog set",
        ),
        (
            "runtime/components/notes/files/large",
            "x".repeat(512 * 1024),
            "runtime/components/notes/files",
            Own,
            "more than 512 KiB",
        ),
        (
            "catalog-sets.yaml",
            "sets: {}\n".into(),
            "sets/team",
            team(),
            "not registered",
        ),
        (
            "sets/team/set.json",
            set_json("https://git.example.com/other/catalog.git", None),
            "sets/team/set.json",
            team(),
            "comes from 'https://git.example.com/other/catalog.git'",
        ),
        (
            "sets/team/set.json",
            set_json("https://git.example.com/team/catalog.git", Some("v1")),
            "sets/team/set.json",
            team(),
            "comes from the ref 'v1'",
        ),
        (
            "sets/team/set.json",
            "{}".into(),
            "sets/team/set.json",
            team(),
            "does not say where it comes from",
        ),
        (
            "runtime/components/notes/files/.GIT/config",
            String::new(),
            "runtime/components/notes/files/.GIT",
            Own,
            "may not hold '.git'",
        ),
        (
            "README.md",
            String::new(),
            "README.md",
            Own,
            "not a file of a catalogue",
        ),
    ];

    for (written, text, file, source, reason) in cases {
        let catalogue = Catalogue::new();
        catalogue.write(written, &text);

        let problems = validate(&catalogue.0);

        assert!(
            problems.iter().any(|problem| problem.file == file
                && problem.source == source
                && problem.reason.contains(reason)),
            "{written}: {problems:#?}"
        );
        // The staged directory is a temporary one: no text names it.
        let root = catalogue.0.display().to_string();
        assert!(
            problems
                .iter()
                .all(|problem| !problem.reason.contains(&root)),
            "{written}: {problems:#?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn nothing_is_read_when_an_entry_is_dangerous_to_open() {
    let catalogue = Catalogue::new();
    let outside = catalogue.0.with_extension("outside");
    fs::write(&outside, "name: private-text\nsteps: [private-text\n").expect("write");
    let component = "sets/team/components/lint/files";
    let links = [
        (format!("{component}/passwd"), Some("component 'team/lint'")),
        ("workflows/leak.yaml".into(), Some("workflow 'leak'")),
        ("catalog-sets.yaml".into(), None),
    ];
    let pipe = "queues/pipe.yaml";
    let large = "profiles/large.yaml";
    // A problem of the content: it is not looked for.
    catalogue.write("workflows/broken.yaml", "name: [");
    catalogue.write(&format!("{component}/own"), "x");
    for (link, _) in &links {
        let link = catalogue.0.join(link);
        let _ = fs::remove_file(&link);
        std::os::unix::fs::symlink(&outside, link).expect("link");
    }
    catalogue.write("queues/other.yaml", "");
    let made = std::process::Command::new("mkfifo")
        .arg(catalogue.0.join(pipe))
        .status()
        .expect("mkfifo");
    assert!(made.success());
    let file = fs::File::create(catalogue.0.join(large)).expect("file");
    file.set_len(20 * 1024 * 1024 + 1).expect("size");

    let problems = validate(&catalogue.0);
    fs::remove_file(&outside).expect("remove");

    let mut files: Vec<&str> = links.iter().map(|(link, _)| link.as_str()).collect();
    files.extend([pipe, large]);
    files.sort_unstable();
    let found: Vec<&str> = problems.iter().map(|p| p.file.as_str()).collect();
    assert_eq!(found, files, "{problems:#?}");
    for (link, item) in links {
        let problem = problems.iter().find(|p| p.file == link).expect(&link);
        assert_eq!(problem.source, CatalogSource::of(&link));
        let shown = problem.item.as_ref().map(ToString::to_string);
        assert_eq!(shown.as_deref(), item, "{link}");
    }
    assert!(!format!("{problems:?}").contains("private-text"));
}
