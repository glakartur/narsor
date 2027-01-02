//! `narsor-cli catalog …` with an owner whose answers the test gives: what
//! stands on the terminal before each question, and what an answer does. The
//! server is the real API; the terminal and the container engine are fakes.

use std::collections::VecDeque;
use std::fs;
use std::io;
use std::sync::{Arc, Mutex};

use clap::Parser;
use futures::future::BoxFuture;
use narsor::api::ClientError;
use narsor::cli::catalog::{operate, operate_with, Terminal};
use narsor::cli::secret::SecretApi;
use narsor::cli::{catalog_text, Cli, Command, EXIT_PROPOSAL, EXIT_USAGE};
use narsor_catalog_client::images::{EngineSettings, LocalEngine};
use narsor_catalog_client::{
    owner_fetcher, BaseView, CatalogueClient, CatalogueServer, ClientOptions, Error, FolderNote,
    LocalSecrets, NewRepository, OwnerFolder, Selection,
};
use narsor_protocol::controller::{ImageCapability, ImageUser};

use crate::catalogue_approval::{
    add_claude_home, docker, fetch_set, fill_with_set, map_local_files, workflow, write, Computer,
    Instance, SetRepository, TempDir, Write,
};
use crate::cli_english_sweep::is_polish;

/// An owner who gives `answers`, one for each question.
struct Owner {
    is_interactive: bool,
    answers: Mutex<VecDeque<&'static str>>,
    screen: Mutex<String>,
}

impl Terminal for Owner {
    fn is_interactive(&self) -> bool {
        self.is_interactive
    }

    fn show(&self, text: &str) {
        self.screen.lock().unwrap().push_str(text);
    }

    fn ask(&self, question: &str) -> BoxFuture<'_, io::Result<String>> {
        self.show(question);
        // What an owner sees of a question, whatever came before it.
        let screen = self.screen.lock().unwrap().clone();
        for shown in ["Instance: ", "Folder: ", "Based on: "] {
            assert!(screen.contains(shown), "{shown} before: {screen}");
        }
        let answer = self.answers.lock().unwrap().pop_front();
        let answer = answer.unwrap_or_else(|| panic!("no answer for: {screen}"));
        self.show(&format!("<{answer}>\n"));
        Box::pin(async move { Ok(answer.to_string()) })
    }
}

/// What a command left: the terminal, and its exit code with the message.
struct Done {
    screen: String,
    exit_code: i32,
    message: String,
}

impl Done {
    fn shows(&self, texts: &[&str]) {
        for text in texts {
            assert!(self.screen.contains(text), "{text:?} in: {}", self.screen);
        }
    }
}

async fn run_with(
    client: &CatalogueClient,
    is_interactive: bool,
    line: &str,
    answers: &[&'static str],
) -> Done {
    let argv = ["narsor-cli", "catalog"].into_iter();
    let cli = Cli::try_parse_from(argv.chain(line.split(' '))).unwrap();
    let Command::Catalog { command } = cli.command else {
        panic!("not a catalog command");
    };
    let owner = Owner {
        is_interactive,
        answers: Mutex::new(answers.iter().copied().collect()),
        screen: Mutex::default(),
    };
    let result = operate(client, command, &owner).await;
    let screen = owner.screen.into_inner().unwrap();
    let left = owner.answers.into_inner().unwrap();
    assert!(left.is_empty(), "not asked for {left:?}: {screen}");
    let (exit_code, message) = match result {
        Ok(()) => (0, String::new()),
        Err(error) => (error.exit_code, error.message),
    };
    assert!(!is_polish(&screen) && !is_polish(&message), "{screen}");
    Done {
        screen,
        exit_code,
        message,
    }
}

async fn run(client: &CatalogueClient, line: &str, answers: &[&'static str]) -> Done {
    run_with(client, true, line, answers).await
}

async fn active_number(client: &CatalogueClient) -> Option<u64> {
    let overview = client.refresh(&Selection::default()).await.unwrap();
    overview.active.map(|version| version.number)
}

#[tokio::test]
async fn an_approval_shows_the_differences_asks_once_and_does_not_fetch() {
    let root = TempDir::new();
    let instance = Instance::start(root.0.join("server")).await;
    let repository = SetRepository::new(&root.0);
    let a = Computer::at(&root.0, "a", "x", instance, Some(repository.clone()));
    fill_with_set(&a);

    // Without a terminal nothing is asked, so nothing is approved.
    let refused = run_with(&a.client, false, "approve --sets", &[]).await;
    assert_eq!(refused.exit_code, EXIT_USAGE);
    assert!(refused.message.contains("terminal"), "{}", refused.message);
    let named = run(&a.client, "approve", &[]).await;
    named.shows(&["approve --sets", "--without team"]);
    assert_eq!((named.exit_code, repository.fetches()), (1, 0));

    // One question for the connection to the repository, one for the rest.
    let first = run(&a.client, "approve --sets", &["y", "y"]).await;
    assert_eq!(first.exit_code, 0, "{}{}", first.screen, first.message);
    first.shows(&[
        "repository: https://git.example.com/team/catalog.git",
        "May git fetch set 'team' with your access?",
        // The complete scripts stand above the question that agrees to them.
        "    | install tool\n",
        "    | install lint\n",
        "agree that the scripts of component/team/lint, component/tool run on this computer?",
        "  <U+001B>[1mStep 1<U+001B>[0m\n",
        "Version 1 is active.",
    ]);
    assert_eq!(repository.fetches(), 1);

    a.write("workflows/build.yaml", &workflow("build", 2));
    let diff = run_with(&a.client, false, "diff", &[]).await;
    assert_eq!(diff.exit_code, EXIT_PROPOSAL);
    let no = run(&a.client, "approve", &["n"]).await;
    assert_eq!((no.exit_code, active_number(&a.client).await), (1, Some(1)));
    let second = run(&a.client, "approve", &["y"]).await;
    for shown in [&diff, &second] {
        shown.shows(&["workflow/build", "    - version: 1\n    + version: 2\n"]);
    }
    second.shows(&["Version 2 is active."]);
    assert_eq!(repository.fetches(), 1, "only --sets fetches");
    assert_eq!(a.builds(), 1);
    assert_eq!(run_with(&a.client, false, "diff", &[]).await.exit_code, 0);
    // A typing error is not a set that is left out.
    for (line, exit_code) in [("diff", EXIT_PROPOSAL), ("approve", 1)] {
        let typed = run(&a.client, &format!("{line} --without teem"), &[]).await;
        typed.shows(&["there is no catalog set 'teem'"]);
        assert_eq!(typed.exit_code, exit_code, "{line}");
    }
}

#[tokio::test]
async fn catalog_diff_lists_each_local_file_slot_with_its_state_and_unused_mappings() {
    let root = TempDir::new();
    let instance = Instance::start(root.0.join("server")).await;
    let repository = SetRepository::new(&root.0);
    let a = Computer::at(&root.0, "a", "x", instance, Some(repository.clone()));
    fill_with_set(&a);
    add_claude_home(
        &repository,
        &a,
        "local_files:\n  - { name: agents, to: .claude/AGENTS.md }\n  \
         - { name: skills, to: .claude/skills, optional: true }\n",
    );
    map_local_files(&a, &[("agents", "~/.claude/AGENTS.md"), ("agnets", "~/x")]);
    write(&a.home, ".claude/AGENTS.md", "# mine\n");
    fetch_set(&a).await;

    let diff = run_with(&a.client, false, "diff", &[]).await;

    diff.shows(&[
        "\nLocal files:\n",
        "  team/claude-home agents -> .claude/AGENTS.md: ~/.claude/AGENTS.md (mapped)\n",
        "  team/claude-home skills -> .claude/skills: no mapping (unmapped (optional))\n",
        "\nWarnings of local files:\n",
        "  `sets.team.local_files.claude-home.agnets`: the set declares no slot 'agnets'",
    ]);
}

#[tokio::test]
async fn catalog_status_names_a_new_set_image_with_its_set() {
    let root = TempDir::new();
    let instance = Instance::start(root.0.join("server")).await;
    let repository = SetRepository::new(&root.0);
    write(
        &repository.dir,
        "narsor-set.yaml",
        "name: Team tools\nworkflows: [flows/review.yaml]\ncomponents: [components/lint]\n\
         runtimes: {runner: runtime/runner.yaml, automation: runtime/automations.yaml}\n",
    );
    let set_runner = "base: debian:trixie-slim\ncomponents: [lint]\n";
    write(&repository.dir, "runtime/runner.yaml", set_runner);
    write(
        &repository.dir,
        "runtime/automations.yaml",
        "base: debian:trixie-slim\n",
    );
    repository.commit();
    let a = Computer::at(
        &root.0,
        "a",
        "x",
        instance.clone(),
        Some(repository.clone()),
    );
    fill_with_set(&a);
    a.write(
        "runtime/runtime-automation.yaml",
        "base: debian:trixie-slim\n",
    );
    let first = run(&a.client, "approve --sets", &["y", "y"]).await;
    assert_eq!(first.exit_code, 0, "{}{}", first.screen, first.message);
    let before = instance.active().await.content.images;
    let keys: Vec<String> = before.keys().map(|key| key.wire()).collect();
    assert_eq!(
        keys,
        ["runner", "automation", "team/runner", "team/automation"]
    );

    a.upstream_has_nothing_new();
    write(
        &repository.dir,
        "runtime/runner.yaml",
        "base: debian:bookworm-slim\ncomponents: [lint]\n",
    );
    repository.commit();
    run(&a.client, "check", &[]).await;
    let status = run(&a.client, "status", &[]).await;

    let new_images: Vec<&str> = status
        .screen
        .lines()
        .filter(|line| line.contains("new image for"))
        .collect();
    assert_eq!(new_images.len(), 1, "{}", status.screen);
    assert!(
        new_images[0].starts_with("  new image for team/runtime-runner: "),
        "{}",
        status.screen
    );
    let second = run(&a.client, "approve", &["y"]).await;
    assert_eq!(second.exit_code, 0, "{}{}", second.screen, second.message);
    let built = a.built_runtimes();
    assert_eq!(built.last().unwrap(), &["team/runner".parse().unwrap()]);
    let after = instance.active().await.content.images;
    for (key, record) in &before {
        let unchanged = after[key] == *record;
        assert_eq!(unchanged, key.wire() != "team/runner", "{key}");
    }
}

#[tokio::test]
async fn a_secret_without_a_value_is_named_with_the_place_to_store_it() {
    let root = TempDir::new();
    let instance = Instance::start(root.0.join("server")).await;
    let state_root = root.0.join("state");
    let client = |local_secrets| {
        let mut options = options(&root, "a", instance.clone());
        options.local_secrets = local_secrets;
        CatalogueClient::new(options)
    };
    let folder = root.0.join("a/catalog");
    write(
        &folder,
        "runtime/runtime-runner.yaml",
        "base: debian:trixie-slim\ncomponents: [tool]\n",
    );
    write(
        &folder,
        "runtime/components/tool/component.yaml",
        "secrets: [{ name: gitlab-token, env: GITLAB_TOKEN }, { name: known, env: KNOWN }]\n",
    );
    write(
        &state_root,
        "narsor-controller-local/secrets/known",
        "VALUE",
    );

    let local = client(Some(LocalSecrets::of(&state_root, None)));
    let here = run(&local, "diff", &[]).await;
    here.shows(&[
        "gitlab-token for runner (runtime/runtime-runner) has no value",
        "narsor-cli secret set gitlab-token --runtime runner < file",
    ]);
    assert!(!here.screen.contains("known for runner"), "{}", here.screen);
    assert!(!here.screen.contains("VALUE"));

    // The values of a server elsewhere cannot be seen: each new name is told.
    let elsewhere = run(&client(None), "diff", &[]).await;
    elsewhere.shows(&["gitlab-token for runner", "known for runner", "cannot see"]);

    // The command reaches the server from any computer, on every backend.
    let kubernetes = ImageCapability::Registry {
        user: ImageUser {
            uid: 1000,
            gid: 1000,
        },
    };
    let targets = [
        ("local", docker(), true, &["gitlab-token"][..]),
        ("remote", docker(), false, &["gitlab-token", "known"][..]),
        (
            "kubernetes",
            kubernetes,
            true,
            &["gitlab-token", "known"][..],
        ),
    ];
    for (backend, target, is_here, expected) in targets {
        instance.set_target(Some(target));
        let local_secrets = is_here.then(|| LocalSecrets::of(&state_root, None));
        let overview = client(local_secrets)
            .refresh(&Selection::default())
            .await
            .unwrap();
        let needs = overview.proposal.unwrap().secrets;
        let names: Vec<&str> = needs.iter().map(|need| need.name.as_str()).collect();
        assert_eq!(names, expected, "{backend}");
        for need in &needs {
            let store = need.store.as_str();
            let command = format!(
                "narsor-cli secret set {} --runtime {} < file",
                need.name.as_str(),
                need.runtime
            );
            assert!(store.contains(&command), "{backend}: {store}");
            for wrong in ["kubectl", "add the key", "on the computer of the server"] {
                assert!(!store.contains(wrong), "{backend}: {store}");
            }
        }
    }
}

/// The options of a computer that needs no engine and no git.
fn options(root: &TempDir, name: &str, server: Arc<dyn CatalogueServer>) -> ClientOptions {
    let home = root.0.join(name);
    ClientOptions {
        state_root: home.join("state"),
        folder: home.join("catalog"),
        address: "https://narsor.example.com".to_string(),
        server,
        engine: Arc::new(LocalEngine::new(EngineSettings::default())),
        fetcher: owner_fetcher(),
        local_secrets: None,
        home: None,
    }
}

#[tokio::test]
async fn an_owner_without_a_folder_gets_an_example_or_the_approved_catalogue() {
    let root = TempDir::new();
    let instance = Instance::start(root.0.join("server")).await;
    let a = Computer::new(&root.0, "a", instance.clone());

    let example = run(&a.client, "approve", &["e"]).await;
    assert_eq!(example.exit_code, 0);
    example.shows(&[
        "(does not exist)",
        "written: runtime/runtime-runner.yaml",
        "Next: change it",
        "narsor-cli catalog approve",
    ]);
    let runner = a.folder.join("runtime/runtime-runner.yaml");
    let text = fs::read_to_string(&runner).unwrap();
    fs::write(&runner, format!("# mine\n{text}")).unwrap();
    let again = a.client.owner_folder().create_example().unwrap();
    assert_eq!(again.written, [], "a folder with a runtime gets nothing");
    let approved = run(&a.client, "approve", &["y"]).await;
    assert_eq!(approved.exit_code, 0, "{}", approved.screen);

    let b = Computer::new(&root.0, "b", instance);
    let downloaded = run(&b.client, "approve", &["d"]).await;
    downloaded.shows(&["before you agree", "narsor-cli catalog check"]);
    let copy = fs::read_to_string(b.folder.join("runtime/runtime-runner.yaml")).unwrap();
    assert!(copy.starts_with("# mine\n"), "{copy}");
}

#[tokio::test]
async fn a_version_that_was_not_sent_and_a_new_address_are_settled_first() {
    let root = TempDir::new();
    let instance = Instance::start(root.0.join("server")).await;
    let a = Computer::new(&root.0, "a", instance.clone());
    a.write("workflows/wf.yaml", &workflow("wf", 1));
    *instance.next_write.lock().unwrap() = Write::IsNotReceived;
    let lost = run(&a.client, "approve", &["y"]).await;
    assert!(lost.message.contains("is kept"), "{}", lost.message);
    a.write("workflows/wf.yaml", &workflow("wf", 2));

    // The same instance and folder, reached in another way.
    let moved = Computer::at(&root.0, "a", "https://new.example.com", instance, None);
    let no_answer = run_with(&moved.client, false, "check", &[]).await;
    assert_eq!(no_answer.exit_code, 1);
    let sent = run(&moved.client, "approve", &["y", "s"]).await;
    assert_eq!(sent.exit_code, 0, "{}{}", sent.screen, sent.message);
    sent.shows(&[
        "known: https://narsor.example.com",
        "now:   https://new.example.com",
        "A send takes the version you approved",
        "    + version: 1\n",
        "Version 1 is active.",
        "Your folder has other changes",
    ]);
    let diff = run(&moved.client, "diff", &[]).await;
    diff.shows(&["    - version: 1\n    + version: 2\n"]);
}

#[tokio::test]
async fn a_conflict_with_another_computer_is_shown_and_closed_by_the_owner() {
    let root = TempDir::new();
    let instance = Instance::start(root.0.join("server")).await;
    let a = Computer::new(&root.0, "a", instance.clone());
    let b = Computer::new(&root.0, "b", instance);
    a.write("workflows/wf.yaml", &workflow("wf", 1));
    run(&a.client, "approve", &["y"]).await;
    run(&b.client, "download", &[]).await;
    a.write("workflows/wf.yaml", &workflow("wf", 2));
    a.write("workflows/new.yaml", &workflow("new", 1));
    run(&a.client, "approve", &["y"]).await;
    b.write("workflows/wf.yaml", &workflow("wf", 3));

    let merged = run(&b.client, "approve", &["y"]).await;
    assert_eq!(merged.exit_code, 1);
    merged.shows(&[
        "version 1; another computer approved a newer one",
        "written: workflows/new.yaml",
        "conflict, not changed: workflow/wf",
    ]);
    let open = run(&b.client, "approve", &[]).await;
    open.shows(&[
        "before both changes",
        "    | version: 1\n",
        "    | version: 3\n",
        "    | version: 2\n",
        "narsor-cli catalog resolve 'workflow/wf'",
    ]);
    run(&b.client, "resolve workflow/wf", &[]).await;
    let approved = run(&b.client, "approve", &["y"]).await;
    approved.shows(&["Version 3 is active."]);

    let restored = run(&b.client, "restore", &["y"]).await;
    restored.shows(&[
        "    - version: 3\n    + version: 2\n",
        "Version 4 is active",
    ]);
    let own = fs::read_to_string(b.folder.join("workflows/wf.yaml")).unwrap();
    assert_eq!(own, workflow("wf", 3), "a restore leaves the folder");
}

#[tokio::test]
async fn new_versions_can_be_skipped_at_the_question() {
    let root = TempDir::new();
    let instance = Instance::start(root.0.join("server")).await;
    let a = Computer::new(&root.0, "a", instance);
    a.write("runtime/runtime-runner.yaml", "base: debian:trixie-slim\n");
    run(&a.client, "approve", &["y"]).await;
    run(&a.client, "check", &[])
        .await
        .shows(&["New versions for runtime-runner:", "tool 1 -> 2"]);

    let skipped = run(&a.client, "approve", &["s"]).await;

    assert_eq!(skipped.exit_code, 0, "{}", skipped.message);
    skipped.shows(&["(skipped)", "There is nothing to approve"]);
    assert_eq!(a.builds(), 1);
}

#[tokio::test]
async fn a_repository_changes_only_the_folder_and_the_next_task_says_so() {
    let root = TempDir::new();
    let instance = Instance::start(root.0.join("server")).await;
    let a = Computer::new(&root.0, "a", instance);
    let folder = a.client.owner_folder();
    let acme = || NewRepository {
        id: "acme".to_string(),
        remote: "https://git.example.com/acme.git".to_string(),
        ..NewRepository::default()
    };
    let refusal = |folder: &OwnerFolder, repository| match folder.add_repository(repository) {
        Err(Error::Refused(reasons)) => reasons[0].to_string(),
        Err(Error::RepositoryId(reason)) => reason.to_string(),
        other => panic!("not refused: {other:?}"),
    };
    assert!(refusal(&folder, acme()).contains("no catalogue folder"));
    assert_eq!(a.client.folder_note().await.unwrap(), None);

    let kept = "# mine\nname: kept\nprovider: git\nremote: https://git.example.com/k.git\n";
    a.write("repositories/kept.yaml", kept);
    let note = a.client.folder_note().await.unwrap();
    assert_eq!(note, Some(FolderNote::NotApproved));
    run(&a.client, "approve", &["y"]).await;
    assert_eq!(a.client.folder_note().await.unwrap(), None);

    let of_set = NewRepository {
        id: "team/acme".to_string(),
        ..acme()
    };
    assert!(refusal(&folder, of_set).contains("set 'team'"));
    let hidden = NewRepository {
        name: Some("a\u{202e}b".to_string()),
        ..acme()
    };
    refusal(&folder, hidden);
    let with_password = NewRepository {
        remote: "https://user:word@git.example.com/acme.git".to_string(),
        ..acme()
    };
    assert!(refusal(&folder, with_password).contains("git_credential"));
    folder.add_repository(acme()).unwrap();
    let note = a.client.folder_note().await.unwrap().unwrap();
    let text = catalog_text::folder_note(&note);
    assert!(text.contains("(repository/acme)"), "{text}");
    let own = fs::read_to_string(a.folder.join("repositories/kept.yaml")).unwrap();
    assert_eq!(own, kept);

    // The active version of another computer is no change of this folder.
    folder.remove_repository("acme").unwrap();
    let overview = a.client.refresh(&Selection::default()).await.unwrap();
    assert_eq!(overview.base, BaseView::Current { number: 1 });
    assert_eq!(a.client.folder_note().await.unwrap(), None);
}

// ---------------------------------------------------------------------
// `catalog set add | edit | show`
// ---------------------------------------------------------------------

const SET_URL: &str = "https://git.example.com/team/catalog.git";

/// A terminal with no header test: it gives the `answers` to the questions.
struct Plain {
    is_interactive: bool,
    answers: Mutex<VecDeque<&'static str>>,
    screen: Mutex<String>,
}

impl Terminal for Plain {
    fn is_interactive(&self) -> bool {
        self.is_interactive
    }

    fn show(&self, text: &str) {
        self.screen.lock().unwrap().push_str(text);
    }

    fn ask(&self, question: &str) -> BoxFuture<'_, io::Result<String>> {
        self.show(question);
        let answer = self.answers.lock().unwrap().pop_front().expect("an answer");
        Box::pin(async move { Ok(answer.to_string()) })
    }
}

/// The owner's secret routes as a fake that stores `runner/gitlab-token`.
struct Stores;

impl SecretApi for Stores {
    fn control_secrets(
        &self,
    ) -> BoxFuture<'_, Result<narsor_protocol::controller::SecretsView, ClientError>> {
        use narsor_protocol::controller::{
            SecretBackend, SecretRuntime, SecretStoreView, SecretsView, StoredSecretName,
        };
        let view = SecretsView {
            backend: SecretBackend::Local,
            stores: SecretRuntime::ALL
                .map(|runtime| SecretStoreView {
                    runtime,
                    store: "a store".into(),
                    problem: None,
                })
                .to_vec(),
            stored: vec![StoredSecretName {
                runtime: SecretRuntime::Runner,
                name: "gitlab-token".into(),
            }],
        };
        Box::pin(async move { Ok(view) })
    }

    fn control_set_secret<'a>(
        &'a self,
        _: narsor_protocol::controller::SecretRuntime,
        _: &'a str,
        _: &'a narsor_protocol::controller::SecretValue,
    ) -> BoxFuture<'a, Result<narsor_protocol::controller::SecretChangeView, ClientError>> {
        panic!("catalog set writes no secret");
    }

    fn control_remove_secret<'a>(
        &'a self,
        _: narsor_protocol::controller::SecretRuntime,
        _: &'a str,
    ) -> BoxFuture<'a, Result<narsor_protocol::controller::SecretChangeView, ClientError>> {
        panic!("catalog set removes no secret");
    }

    fn declared_secrets(
        &self,
    ) -> BoxFuture<'_, Result<Vec<narsor_catalog_client::DeclaredSecret>, String>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

async fn run_set(
    client: &CatalogueClient,
    is_interactive: bool,
    line: &str,
    answers: &[&'static str],
) -> Done {
    let argv = ["narsor-cli", "catalog", "set"].into_iter();
    let cli = Cli::try_parse_from(argv.chain(line.split(' '))).unwrap();
    let Command::Catalog { command } = cli.command else {
        panic!("not a catalog command");
    };
    let owner = Plain {
        is_interactive,
        answers: Mutex::new(answers.iter().copied().collect()),
        screen: Mutex::default(),
    };
    let result = operate_with(client, Some(&Stores), command, &owner).await;
    let screen = owner.screen.into_inner().unwrap();
    let (exit_code, message) = match result {
        Ok(()) => (0, String::new()),
        Err(error) => (error.exit_code, error.message),
    };
    assert!(!is_polish(&screen) && !is_polish(&message), "{screen}");
    Done {
        screen,
        exit_code,
        message,
    }
}

/// A computer with a folder and the repository of `team`, whose component
/// `lint` has a required slot `agents` and an optional slot `notes`.
async fn set_owner() -> (TempDir, Computer) {
    let root = TempDir::new();
    let instance = Instance::start(root.0.join("server")).await;
    let repository = SetRepository::new(&root.0);
    write(
        &repository.dir,
        "components/lint/component.yaml",
        "install: install.sh\nversion: version.sh\n\
         local_files: [{ name: agents, to: .claude/AGENTS.md }, \
         { name: notes, to: .claude/NOTES.md, optional: true }]\n",
    );
    repository.commit();
    let a = Computer::at(&root.0, "a", "x", instance, Some(repository));
    a.write("workflows/build.yaml", &workflow("build", 1));
    (root, a)
}

fn sets_file(a: &Computer) -> String {
    fs::read_to_string(a.folder.join("catalog-sets.yaml")).unwrap_or_default()
}

#[tokio::test]
async fn a_set_that_the_rules_refuse_exits_with_an_error_names_the_field_and_writes_nothing() {
    let (_root, a) = set_owner().await;
    a.write("catalog-sets.yaml", "# mine\nsets: {}\n");

    for (line, field) in [
        (
            "add local --url https://git.example.com/t.git --file narsor-set.yaml",
            "prefix",
        ),
        (
            "add other --url https://user:token@host/r.git --file narsor-set.yaml",
            "url",
        ),
        (
            "add other --url ftp://host/r.git --file narsor-set.yaml",
            "url",
        ),
        (
            "add Bad/Prefix --url https://git.example.com/t.git --file x.yaml",
            "prefix",
        ),
    ] {
        let done = run_set(&a.client, false, line, &[]).await;

        assert_ne!(done.exit_code, 0, "{line}");
        assert!(done.message.starts_with(field), "{line}: {}", done.message);
        assert!(!done.message.contains("token@"), "{}", done.message);
        assert_eq!(sets_file(&a), "# mine\nsets: {}\n", "{line}");
    }
}

#[tokio::test]
async fn a_set_is_added_after_the_fetch_consent_with_its_slot_and_is_not_approved() {
    let (_root, a) = set_owner().await;
    let agents = a.home.join("AGENTS.md");
    write(&a.home, "AGENTS.md", "be kind\n");
    let line = format!(
        "add team --url {SET_URL} --file narsor-set.yaml --credential other-token \
         --local-file lint.agents={}",
        agents.display()
    );

    let done = run_set(&a.client, true, &line, &["y"]).await;

    assert_eq!(done.exit_code, 0, "{}{}", done.screen, done.message);
    done.shows(&[
        "May git fetch",
        "Added the set 'team'.",
        "not approved yet",
        "No value yet: other-token",
    ]);
    let file = sets_file(&a);
    assert!(file.contains("team:"), "{file}");
    assert!(
        file.contains(&format!("agents: {}", agents.display())),
        "{file}"
    );
    assert!(file.contains("- other-token"), "{file}");
}

#[tokio::test]
async fn an_edit_changes_what_is_given_and_keeps_every_other_line() {
    let (_root, a) = set_owner().await;
    let old = format!(
        "# our sets\nsets:\n  # the team\n  team:\n    url: {SET_URL}\n    ref: main\n    file: \
         narsor-set.yaml\n\n  other:\n    url: https://git.example.com/o.git\n    file: f.yaml\n"
    );
    a.write("catalog-sets.yaml", &old);

    let first = run_set(
        &a.client,
        false,
        "edit team --no-ref --credential gitlab-token",
        &[],
    )
    .await;

    assert_eq!(first.exit_code, 0, "{}{}", first.screen, first.message);
    let added = sets_file(&a);
    assert!(!added.contains("ref: main"), "{added}");
    assert!(added.contains("- gitlab-token"), "{added}");
    assert!(
        added.starts_with("# our sets\nsets:\n  # the team\n  team:\n"),
        "{added}"
    );
    assert!(
        added.ends_with("\n  other:\n    url: https://git.example.com/o.git\n    file: f.yaml\n")
    );

    let second = run_set(
        &a.client,
        false,
        "edit team --no-credential gitlab-token",
        &[],
    )
    .await;

    assert_eq!(second.exit_code, 0, "{}{}", second.screen, second.message);
    assert!(!sets_file(&a).contains("gitlab-token"), "{}", sets_file(&a));
    let unknown = run_set(&a.client, false, "edit team --no-credential nothing", &[]).await;
    assert_ne!(unknown.exit_code, 0);
    assert!(
        unknown.message.starts_with("credentials"),
        "{}",
        unknown.message
    );
}

#[tokio::test]
async fn without_a_terminal_and_a_consent_the_set_is_saved_and_the_slots_are_not_read() {
    let (_root, a) = set_owner().await;

    let done = run_set(
        &a.client,
        false,
        &format!("add team --url {SET_URL} --file narsor-set.yaml"),
        &[],
    )
    .await;

    assert_eq!(done.exit_code, 0, "{}{}", done.screen, done.message);
    done.shows(&["The slots were not read", "waits for your consent"]);
    assert!(sets_file(&a).contains("team:"), "{}", sets_file(&a));
}

#[tokio::test]
async fn show_lists_the_slots_and_the_state_of_each_secret_and_never_a_value() {
    let (_root, a) = set_owner().await;
    write(&a.home, "AGENTS.md", "be kind\n");
    // An optional slot whose path is not there is empty, as for the approval.
    let add = format!(
        "add team --url {SET_URL} --file narsor-set.yaml --credential gitlab-token \
         --credential other-token --local-file lint.agents={} --local-file lint.notes={}",
        a.home.join("AGENTS.md").display(),
        a.home.join("no-notes.md").display()
    );
    let added = run_set(&a.client, true, &add, &["y"]).await;
    assert_eq!(added.exit_code, 0, "{}{}", added.screen, added.message);

    let done = run_set(&a.client, false, "show team --json", &[]).await;

    assert_eq!(done.exit_code, 0, "{}{}", done.screen, done.message);
    let json: serde_json::Value = serde_json::from_str(&done.screen).unwrap();
    assert_eq!(json["prefix"], "team");
    assert_eq!(json["read"]["state"], "read");
    let slots: Vec<(&str, &str, &str)> = json["slots"]
        .as_array()
        .unwrap()
        .iter()
        .map(|slot| {
            (
                slot["component"].as_str().unwrap(),
                slot["slot"].as_str().unwrap(),
                slot["state"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        slots,
        [
            ("lint", "agents", "mapped"),
            ("lint", "notes", "unmapped_optional")
        ]
    );
    let secrets: Vec<(&str, bool)> = json["secrets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|secret| {
            (
                secret["name"].as_str().unwrap(),
                secret["has_value"].as_bool().unwrap(),
            )
        })
        .collect();
    assert_eq!(secrets, [("gitlab-token", true), ("other-token", false)]);
    let text = run_set(&a.client, false, "show team", &[]).await;
    text.shows(&[
        "gitlab-token (runner): has a value",
        "other-token (runner): no value",
    ]);
}
