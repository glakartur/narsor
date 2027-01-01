//! The automation catalogue as the control plane reads it through the
//! launch resolver, also when a file of the active version cannot be used. An
//! approval refuses such a file, so the tests damage it in the version.

use std::fs;
use std::path::{Path, PathBuf};

use crate::automation_support::write;
use crate::environment_support::{active_files, resolver, seed_catalog};
use narsor_engine::automations::HookPhase;
use narsor_engine::environment::LaunchResolver;
use narsor_exec::catalog_sets::{SetMeta, SetStore};

/// A seeded catalogue root that deletes itself.
struct TempRoot(PathBuf);

impl TempRoot {
    fn new() -> Self {
        let path =
            std::env::temp_dir().join(format!("narsor-automations-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&path).expect("create temp root");
        seed_catalog(&path);
        Self(path)
    }

    fn write(&self, relative: &str, text: &str) {
        let path = self.0.join(relative);
        fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        fs::write(path, text).expect("write");
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn an_always_queue_loads_and_one_with_the_removed_tasks_is_a_problem() {
    let root = TempRoot::new();
    root.write(
        "automations/jira-new-issues/automation.yaml",
        "description: New Jira issues become tasks\n",
    );
    root.write(
        "automations/jira-new-issues/check.sh",
        "#!/bin/sh\nexit 0\n",
    );
    let queue = "automations: [jira-new-issues]\nmode: always\nschedule: {interval_secs: 600}\n";
    root.write("queues/jira-intake.yaml", queue);
    let resolver = resolver(root.path());
    write(
        &active_files(root.path()),
        "queues/old-intake.yaml",
        &format!("{queue}tasks: {{workflow_id: wf}}\n"),
    );

    let catalogue = resolver.catalogue();
    let load = catalogue.automations();

    assert!(load.queues.contains_key("jira-intake"));
    assert!(!load.queues.contains_key("old-intake"));
    assert_eq!(load.problems.len(), 1, "{:?}", load.problems);
    assert_eq!(load.problems[0].file, Path::new("queues/old-intake.yaml"));
    assert!(load.problems[0].reason.contains("'tasks' is removed"));
    let script = catalogue
        .automation_script("jira-new-issues", HookPhase::Check)
        .expect("check script");
    assert_eq!(script.text, "#!/bin/sh\nexit 0\n");
}

/// Commits a generation of the set `team` through the set store, with the
/// given files (path relative to the generation, text).
fn commit_team_set(root: &Path, files: &[(&str, &str)]) {
    let store = SetStore::new(root);
    let staging = store.begin("team", "0123456789ab").expect("staging");
    for (relative, text) in files {
        let path = staging.path().join(relative);
        fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        fs::write(path, text).expect("write");
    }
    let meta = SetMeta {
        name: "Team tools".into(),
        description: None,
        url: "https://git.example.com/team/catalog.git".into(),
        git_ref: None,
        commit: "0123456789ab".into(),
        fetched_at: chrono::Utc::now(),
        egress: Vec::new(),
    };
    store.commit(staging, &meta).expect("commit");
}

#[test]
fn a_set_automation_that_is_gone_leaves_its_queue_incomplete() {
    // AE3: the next load no longer has `team/ci-green`.
    let root = TempRoot::new();
    root.write(
        "automations/jira-new-issues/automation.yaml",
        "description: New Jira issues become tasks\n",
    );
    root.write("automations/jira-new-issues/check.sh", "exit 0\n");
    root.write(
        "queues/jira-intake.yaml",
        "automations: [jira-new-issues]\nmode: always\nschedule: {interval_secs: 600}\n",
    );
    let queue = "automations: [ci-green]\nmode: on_episodes\nschedule: {interval_secs: 600}\n";
    commit_team_set(
        root.path(),
        &[
            (
                "automations/ci-green/automation.yaml",
                "description: CI is green\n",
            ),
            ("automations/ci-green/check.sh", "exit 0\n"),
            ("queues/review.yaml", queue),
        ],
    );
    root.write(
        "catalog-sets.yaml",
        "sets:\n  team: {url: 'https://git.example.com/team/catalog.git', \
         file: narsor-set.yaml}\n",
    );
    let resolver = resolver(root.path());
    let before = resolver.catalogue().automations();

    let gone = active_files(root.path()).join("sets/team/automations/ci-green");
    fs::remove_dir_all(gone).unwrap();
    let after = resolver.catalogue().automations();

    assert_eq!(before.problems, Vec::new());
    assert_eq!(before.queues["team/review"].automations, ["team/ci-green"]);
    assert!(after.queues.contains_key("jira-intake"));
    assert!(!after.queues.contains_key("team/review"));
    assert_eq!(after.problems.len(), 1, "{:?}", after.problems);
    assert_eq!(
        after.problems[0].file,
        Path::new("sets/team/queues/review.yaml")
    );
    assert!(after.problems[0].reason.contains("not in the catalogue"));
}
