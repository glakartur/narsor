//! The editor of a catalog set on the owner's computer: the checks of a form,
//! the read of the set file with the consent of a check, the secrets of the
//! set, and the save into `catalog-sets.yaml`.
//!
//! The server is the real API, and the set is a real git repository.

use std::fs;
use std::path::Path;
use std::sync::Arc;

use narsor_catalog_client::{
    CheckScope, ConsentKind, Error, Prompts, SetForm, SetPreview, SetRead,
};
use narsor_protocol::controller::{
    ImageCapability, SecretBackend, SecretRuntime, SecretStoreView, SecretsView, StoredSecretName,
};

use crate::catalogue_approval::{workflow, write, Computer, Instance, SetRepository, TempDir};

const SET_URL: &str = "https://git.example.com/team/catalog.git";

const SLOTS: &str = "install: install.sh\nversion: version.sh\n\
    local_files: [{ name: agents, to: .claude/AGENTS.md }, \
    { name: notes, to: .claude/NOTES.md, optional: true }]\n";

/// A computer with a folder, and the repository of the set `team`, whose
/// component `lint` declares a required slot `agents` and an optional `notes`.
async fn owner() -> (TempDir, Arc<Instance>, Arc<SetRepository>, Computer) {
    let root = TempDir::new();
    let instance = Instance::start(root.0.join("server")).await;
    let repository = SetRepository::new(&root.0);
    write(&repository.dir, "components/lint/component.yaml", SLOTS);
    repository.commit();
    let a = Computer::at(
        &root.0,
        "a",
        "x",
        instance.clone(),
        Some(repository.clone()),
    );
    a.write("workflows/build.yaml", &workflow("build", 1));
    (root, instance, repository, a)
}

fn team() -> SetForm {
    SetForm {
        prefix: "team".to_string(),
        url: SET_URL.to_string(),
        git_ref: None,
        file: "narsor-set.yaml".to_string(),
        credentials: Vec::new(),
        local_files: Default::default(),
    }
}

fn sets_file(a: &Computer) -> String {
    fs::read_to_string(a.folder.join("catalog-sets.yaml")).unwrap_or_default()
}

/// Reads the set file of `form` after the consent of the owner.
async fn read(a: &Computer, form: &SetForm, is_new: bool) -> SetPreview {
    let mut answer = a
        .client
        .read_set(form, is_new, Prompts::Never)
        .await
        .unwrap();
    if let SetRead::Waiting(waiting) = &answer {
        a.client.agree_fetch(form, &waiting.id).await.unwrap();
        answer = a
            .client
            .read_set(form, is_new, Prompts::Never)
            .await
            .unwrap();
    }
    match answer {
        SetRead::Read(preview) => preview,
        SetRead::Waiting(_) => panic!("the consent was given"),
    }
}

fn fields(error: &Error) -> Vec<String> {
    match error {
        Error::Fields(problems) => problems
            .iter()
            .map(|problem| problem.field.clone())
            .collect(),
        other => panic!("not a refusal of fields: {other}"),
    }
}

fn files_named(dir: &Path, start: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with(start) {
                found.push(name);
            }
            if entry.path().is_dir() {
                pending.push(entry.path());
            }
        }
    }
    found
}

#[tokio::test]
async fn a_form_with_a_wrong_field_is_refused_with_the_field_named_and_the_file_stays() {
    let (_root, _instance, _repository, a) = owner().await;
    a.write(
        "catalog-sets.yaml",
        &format!("sets:\n  team:\n    url: {SET_URL}\n    file: narsor-set.yaml\n"),
    );
    let before = sets_file(&a);
    let opened = a.client.open_set(None).await.unwrap();
    let cases = [
        (
            "the prefix of the owner's catalogue",
            SetForm {
                prefix: "local".into(),
                ..team()
            },
            "prefix",
            "reserved",
        ),
        (
            "a prefix that is in the file",
            SetForm {
                prefix: "team".into(),
                ..team()
            },
            "prefix",
            "already registered",
        ),
        (
            "a prefix that is not valid",
            SetForm {
                prefix: "Bad/Prefix".into(),
                ..team()
            },
            "prefix",
            "",
        ),
        (
            "an address that is not https or SSH",
            SetForm {
                prefix: "other".into(),
                url: "ftp://x".into(),
                ..team()
            },
            "url",
            "",
        ),
        (
            "an address with a token",
            SetForm {
                prefix: "other".into(),
                url: "https://user:token@host/r.git".into(),
                ..team()
            },
            "url",
            "",
        ),
        (
            "an empty set file",
            SetForm {
                prefix: "other".into(),
                file: String::new(),
                ..team()
            },
            "file",
            "",
        ),
        (
            "a name of a credential that is not valid",
            SetForm {
                prefix: "other".into(),
                credentials: vec!["bad name".into()],
                ..team()
            },
            "credentials",
            "",
        ),
    ];

    for (case, form, field, words) in cases {
        let error = a
            .client
            .save_set(&form, true, &opened.stamp)
            .await
            .unwrap_err();

        assert!(
            fields(&error).contains(&field.to_string()),
            "{case}: {error}"
        );
        assert!(error.to_string().contains(words), "{case}: {error}");
        assert!(!error.to_string().contains("token@"), "{case}: {error}");
        assert_eq!(sets_file(&a), before, "{case}");
    }
}

#[tokio::test]
async fn a_new_set_asks_the_fetch_consent_once_then_lists_its_slots_and_is_saved() {
    let (root, _instance, repository, a) = owner().await;
    let opened = a.client.open_set(None).await.unwrap();
    assert!(opened.is_new);
    let form = team();

    let first = a
        .client
        .read_set(&form, true, Prompts::Never)
        .await
        .unwrap();

    let SetRead::Waiting(waiting) = first else {
        panic!("no consent was given yet");
    };
    assert_eq!(waiting.kind, ConsentKind::FetchRepository);
    assert_eq!(repository.fetches(), 0);
    assert_eq!(
        a.client.agree_fetch(&team(), &waiting.id).await.is_ok(),
        true
    );
    let preview = read(&a, &form, true).await;
    let slots: Vec<_> = preview
        .slots
        .iter()
        .map(|slot| (slot.component.as_str(), slot.slot.as_str(), slot.optional))
        .collect();
    assert_eq!(slots, [("lint", "agents", false), ("lint", "notes", true)]);
    assert_eq!(repository.fetches(), 1);
    assert_eq!(
        files_named(&root.0.join("a").join("state"), "editor-"),
        Vec::<String>::new()
    );

    write(&a.home, "agents.md", "be kind\n");
    let mut mapped = form.clone();
    mapped
        .local_files
        .entry("lint".into())
        .or_default()
        .insert("agents".into(), "~/agents.md".into());
    let saved = a
        .client
        .save_set(&mapped, true, &opened.stamp)
        .await
        .unwrap();

    assert_eq!(saved.prefix.as_str(), "team");
    assert!(sets_file(&a).contains("team:"), "{}", sets_file(&a));
    assert!(
        sets_file(&a).contains("agents: ~/agents.md"),
        "{}",
        sets_file(&a)
    );
    // The consent of the editor is the consent of a check.
    let checked = a
        .client
        .check_scope(CheckScope::Set("team".into()), Prompts::Never)
        .await
        .unwrap();
    assert_eq!(checked.problems, []);
    assert_eq!(repository.fetches(), 2);
}

#[tokio::test]
async fn a_failed_fetch_keeps_the_form_and_a_second_read_with_the_right_ref_works() {
    let (_root, _instance, _repository, a) = owner().await;
    let wrong = SetForm {
        git_ref: Some("no-such-branch".into()),
        ..team()
    };
    let first = a
        .client
        .read_set(&wrong, true, Prompts::Never)
        .await
        .unwrap();
    let SetRead::Waiting(waiting) = first else {
        panic!("no consent yet")
    };
    a.client.agree_fetch(&wrong, &waiting.id).await.unwrap();

    let error = a
        .client
        .read_set(&wrong, true, Prompts::Never)
        .await
        .unwrap_err();

    assert!(matches!(error, Error::Refused(_)), "{error}");
    let right = SetForm {
        git_ref: Some("main".into()),
        ..team()
    };
    let preview = read(&a, &right, true).await;
    assert_eq!(preview.slots.len(), 2);
}

#[tokio::test]
async fn a_required_slot_without_a_file_refuses_the_save_and_an_optional_one_may_stay_empty() {
    let (_root, _instance, _repository, a) = owner().await;
    let opened = a.client.open_set(None).await.unwrap();
    read(&a, &team(), true).await;
    let mapped = |agents: Option<&str>, notes: Option<&str>| {
        let mut form = team();
        let slots = form.local_files.entry("lint".into()).or_default();
        for (slot, path) in [("agents", agents), ("notes", notes)] {
            if let Some(path) = path {
                slots.insert(slot.into(), path.into());
            }
        }
        form
    };

    let missing = a
        .client
        .save_set(&mapped(Some("~/missing.md"), None), true, &opened.stamp)
        .await
        .unwrap_err();
    let empty = a
        .client
        .save_set(&mapped(None, None), true, &opened.stamp)
        .await
        .unwrap_err();

    assert_eq!(fields(&missing), ["local_files.lint.agents"]);
    assert!(missing.to_string().contains("lint.agents"), "{missing}");
    assert_eq!(fields(&empty), ["local_files.lint.agents"]);
    assert_eq!(sets_file(&a), "");
    write(&a.home, "agents.md", "x\n");
    let saved = a
        .client
        .save_set(
            &mapped(Some("~/agents.md"), Some("~/missing-notes.md")),
            true,
            &opened.stamp,
        )
        .await
        .unwrap();
    assert_eq!(saved.warnings.len(), 1, "{:?}", saved.warnings);
    assert!(saved.warnings[0].as_str().contains("lint.notes"));
}

#[tokio::test]
async fn an_edit_changes_only_the_lines_of_its_set_and_a_new_set_goes_to_the_end() {
    let (_root, _instance, _repository, a) = owner().await;
    let old = format!(
        "# My sets\nsets:\n  a:\n    url: https://git.example.com/a.git\n    file: f.yaml\n\n  \
         # the one to edit\n  b:\n    url: {SET_URL}\n    file: narsor-set.yaml\n\n  c:\n    url: \
         https://git.example.com/c.git\n    file: f.yaml\n# end\n"
    );
    a.write("catalog-sets.yaml", &old);
    write(&a.home, "agents.md", "x\n");
    let opened = a.client.open_set(Some("b")).await.unwrap();
    assert!(!opened.is_new);
    let mut form = opened.form.clone();
    form.credentials = vec!["gitlab-token".into()];
    form.local_files
        .entry("lint".into())
        .or_default()
        .insert("agents".into(), "~/agents.md".into());
    read(&a, &form, false).await;

    a.client
        .save_set(&form, false, &opened.stamp)
        .await
        .unwrap();

    let new = sets_file(&a);
    let (before_b, _) = old.split_once("  b:\n").unwrap();
    let (_, from_c) = old.split_once("\n  c:\n").unwrap();
    assert!(new.starts_with(before_b), "{new}");
    assert!(new.ends_with(&format!("\n  c:\n{from_c}")), "{new}");
    assert!(new.contains("gitlab-token"), "{new}");

    let opened = a.client.open_set(None).await.unwrap();
    let d = SetForm {
        prefix: "d".into(),
        ..team()
    };
    read(&a, &d, true).await;
    write(&a.home, "agents.md", "x\n");
    let mut d = d;
    d.local_files
        .entry("lint".into())
        .or_default()
        .insert("agents".into(), "~/agents.md".into());
    a.client.save_set(&d, true, &opened.stamp).await.unwrap();
    let with_d = sets_file(&a);
    assert!(with_d.starts_with(&new), "{with_d}");
    assert!(with_d[new.len()..].contains("  d:\n"), "{with_d}");
}

#[tokio::test]
async fn a_file_that_changed_on_the_disk_refuses_the_save_and_is_kept() {
    let (_root, _instance, _repository, a) = owner().await;
    let opened = a.client.open_set(None).await.unwrap();
    a.write("catalog-sets.yaml", "# someone else wrote this\nsets: {}\n");

    let error = a
        .client
        .save_set_unread(&team(), true, &opened.stamp)
        .await
        .unwrap_err();

    assert_eq!(error, Error::Changed);
    assert_eq!(sets_file(&a), "# someone else wrote this\nsets: {}\n");
}

#[tokio::test]
async fn a_save_needs_a_read_of_the_same_values_and_the_unread_save_checks_the_paths_it_has() {
    let (_root, _instance, _repository, a) = owner().await;
    let opened = a.client.open_set(None).await.unwrap();

    let unread = a
        .client
        .save_set(&team(), true, &opened.stamp)
        .await
        .unwrap_err();
    read(&a, &team(), true).await;
    let other_ref = SetForm {
        git_ref: Some("main".into()),
        ..team()
    };
    let changed = a
        .client
        .save_set(&other_ref, true, &opened.stamp)
        .await
        .unwrap_err();
    let mut missing = team();
    missing
        .local_files
        .entry("lint".into())
        .or_default()
        .insert("agents".into(), "~/missing.md".into());
    let unread_missing = a
        .client
        .save_set_unread(&missing, true, &opened.stamp)
        .await
        .unwrap_err();

    assert!(
        unread.to_string().contains("read the set file again"),
        "{unread}"
    );
    assert!(
        changed.to_string().contains("read the set file again"),
        "{changed}"
    );
    assert_eq!(fields(&unread_missing), ["local_files.lint.agents"]);
    assert_eq!(sets_file(&a), "");
    a.client
        .save_set_unread(&team(), true, &opened.stamp)
        .await
        .unwrap();
    assert!(sets_file(&a).contains("team:"));
}

fn view(stored: &[(SecretRuntime, &str)]) -> SecretsView {
    SecretsView {
        backend: SecretBackend::Local,
        stores: SecretRuntime::ALL
            .map(|runtime| SecretStoreView {
                runtime,
                store: "a store".into(),
                problem: None,
            })
            .to_vec(),
        stored: stored
            .iter()
            .map(|(runtime, name)| StoredSecretName {
                runtime: *runtime,
                name: name.to_string(),
            })
            .collect(),
    }
}

#[tokio::test]
async fn the_secrets_of_the_set_have_a_state_and_never_a_value() {
    let (_root, instance, repository, a) = owner().await;
    write(
        &repository.dir,
        "narsor-set.yaml",
        "name: Team tools\nworkflows: [flows/review.yaml]\ncomponents: [components/lint]\n\
         runtimes: {runner: runtime/runner.yaml}\n",
    );
    write(
        &repository.dir,
        "components/lint/component.yaml",
        &format!("{SLOTS}secrets: [{{ name: GH_TOKEN, env: GH_TOKEN }}]\n"),
    );
    write(
        &repository.dir,
        "runtime/runner.yaml",
        "base: debian:trixie-slim\ncomponents: [lint]\n",
    );
    repository.commit();
    // Another entry that cannot be used does not stop the read.
    a.write(
        "catalog-sets.yaml",
        "sets:\n  other:\n    url: ftp://x\n    file: f.yaml\n",
    );
    let form = SetForm {
        credentials: vec!["gitlab-token".into()],
        ..team()
    };

    let preview = read(&a, &form, true).await;
    let joined = preview
        .clone()
        .with_state(&view(&[(SecretRuntime::Runner, "gitlab-token")]));

    let rows: Vec<_> = joined
        .secrets
        .iter()
        .map(|secret| (secret.name.as_str(), secret.runtime, secret.has_value))
        .collect();
    assert_eq!(
        rows,
        [
            ("GH_TOKEN", SecretRuntime::Runner, Some(false)),
            ("gitlab-token", SecretRuntime::Runner, Some(true)),
        ]
    );
    let json = serde_json::to_value(&joined.secrets[0]).unwrap();
    let mut keys: Vec<_> = json.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(keys, ["has_value", "items", "name", "runtime"]);

    // In process mode a task gets no secret of a runtime.
    instance.set_target(Some(ImageCapability::None));
    let process = read(&a, &form, true).await;
    let names: Vec<_> = process
        .secrets
        .iter()
        .map(|secret| secret.name.as_str())
        .collect();
    assert_eq!(names, ["gitlab-token"]);
}
