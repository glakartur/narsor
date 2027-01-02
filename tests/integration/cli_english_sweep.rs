//! Every text that `narsor-cli` prints for a person is English, also the texts
//! that the server writes for it: the offers, the refusals and the task lines
//! of a task in several states are read from a served control plane, and no
//! Polish letter or Polish word may be in them. The wire keys that stay Polish
//! on purpose are cut out first. The command line takes no language option.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use chrono::{Duration, Utc};
use clap::Parser;
use futures::future::BoxFuture;
use narsor::cli::task_text;
use narsor::cli::{egress, egress_text, secret, Cli, Command};
use narsor_api_client::api::token::TokenSource;
use narsor_api_client::api::{ApiClient, ClientError};
use narsor_catalog_client::DeclaredSecret;
use narsor_engine::config::file;
use narsor_engine::config::Scope;
use narsor_engine::controller_protocol::{
    OwnerCommandRequest, ProtocolService, RefreshEnvironmentRequest,
};
use narsor_engine::domain::TaskId;
use narsor_engine::orchestration::{
    ControlPlane, ControllerReport, LeaseToken, Observation, ObservedSummary, OwnerCommand,
};
use narsor_engine::persistence::ServerStatePaths;
use narsor_exec::catalog_sets::{FetchError, ReadRegistrations, SetFetcher, SetSync};
use narsor_protocol::controller::{
    CreateTaskRequest, LaunchRequest, MoveTaskRequest, MoveTaskTarget, SecretChangeView,
    SecretRuntime, SecretValue, SecretsView, SubmitCommentRequest, TaskSummary,
};
use narsor_server::api::{start_with_services, ApiHandle, ApiServices};

const TASK: &str = "task-sweep";

/// The wire keys that keep their Polish value on purpose.
const FIXED_KEYS: [&str; 5] = [
    "Wiadomość dla agenta",
    "Komentarz dla agenta",
    "Wzorzec polecenia",
    "variables (klucz=wartość)",
    "komentarz",
];

/// Polish words that have no Polish letter.
const POLISH_WORDS: [&str; 16] = [
    "zadanie",
    "zadania",
    "krok",
    "kroku",
    "jest",
    "nie",
    "czeka",
    "odpowiedz",
    "uruchom",
    "brak",
    "wybierz",
    "napisz",
    "zatwierdz",
    "uzasadnienia",
    "komentarza",
    "workflow nie",
];

pub(crate) fn is_polish(text: &str) -> bool {
    let mut text = text.to_string();
    for key in FIXED_KEYS {
        text = text.replace(key, "");
    }
    if text.chars().any(|c| "ąćęłńóśźżĄĆĘŁŃÓŚŹŻ".contains(c)) {
        return true;
    }
    let lower = text.to_lowercase();
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect();
    POLISH_WORDS.iter().any(|polish| {
        if polish.contains(' ') {
            lower.contains(polish)
        } else {
            words.contains(polish)
        }
    })
}

struct Fixture {
    root: PathBuf,
    service: Arc<ProtocolService>,
    _server: ApiHandle,
    client: ApiClient,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Fixture {
    async fn new() -> Self {
        let root = std::env::temp_dir().join(format!("narsor-sweep-{}", uuid::Uuid::new_v4()));
        let state = root.join("state");
        let catalog = root.join("catalog");
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(&catalog).unwrap();
        let resolver = crate::environment_support::seeded_resolver(&state);
        let service = Arc::new(ProtocolService::new(
            ControlPlane::new(ServerStatePaths::new(&state)),
            resolver,
        ));
        let server = start_with_services(ApiServices {
            control: Some(Arc::clone(&service)),
            ..ApiServices::default()
        })
        .await
        .expect("start the server");
        let client = ApiClient::remote(
            &format!("http://{}", server.addr()),
            TokenSource::Static(server.token().to_string()),
        )
        .expect("a loopback client");
        Self {
            root,
            service,
            _server: server,
            client,
        }
    }

    async fn create_task(&self) {
        self.client
            .create_control_task(&CreateTaskRequest {
                task_id: Some(TASK.to_string()),
                launch: LaunchRequest {
                    workflow_id: "wf".to_string(),
                    workflow_version: 1,
                    inputs: serde_json::json!({}),
                    workspaces: Default::default(),
                    profile: None,
                    harness: None,
                    resources: None,
                    ticket: None,
                    title: None,
                },
            })
            .await
            .expect("create the task");
    }

    fn start(&self) -> LeaseToken {
        let lease = self
            .service
            .control_plane()
            .acquire_lease("controller-sweep", Duration::days(1))
            .expect("acquire lease")
            .token();
        self.service.reschedule();
        self.report(&lease, Observation::StartAccepted);
        lease
    }

    fn report(&self, lease: &LeaseToken, observation: Observation) {
        let task_id = TaskId::parse(TASK).unwrap();
        let generation = self
            .service
            .control_plane()
            .task(&task_id)
            .unwrap()
            .generation;
        self.service
            .control_plane()
            .report(ControllerReport {
                task_id,
                lease: lease.clone(),
                desired_generation: generation,
                observation,
                resource: None,
                summary: ObservedSummary {
                    termination: None,
                    workload_present: true,
                    storage_present: true,
                    runner_status: None,
                    detail: None,
                    cause: None,
                    remaining: Vec::new(),
                },
                observed_at: Utc::now(),
            })
            .expect("controller report");
    }

    /// What a person reads of the task: the summary with its offers and the
    /// lines that the CLI draws from it.
    async fn task_texts(&self) -> Vec<String> {
        let task: TaskSummary = self.client.control_task(TASK).await.unwrap();
        let mut texts = vec![
            serde_json::to_string(&task.actions).unwrap(),
            task_text::list_line(&task),
        ];
        let lines = task_text::header_lines(&task)
            .into_iter()
            .chain(task_text::attention_lines(&task))
            .chain(task_text::state_hint(&task))
            .chain(task_text::detail_lines(&task, None, None));
        texts.extend(lines.map(|line| line.text));
        texts
    }

    /// The refusals that the owner's commands get in the task's state.
    async fn refusals(&self) -> Vec<String> {
        let task = self.client.control_task(TASK).await.unwrap();
        let generation = Some(task.generation);
        let mut results: Vec<Result<(), ClientError>> = Vec::new();
        results.push(
            self.client
                .control_refresh_environment(
                    TASK,
                    &RefreshEnvironmentRequest {
                        expected_generation: generation,
                    },
                )
                .await
                .map(|_| ()),
        );
        results.push(
            self.client
                .control_comment(
                    TASK,
                    &SubmitCommentRequest {
                        text: "go on".to_string(),
                        idempotency_key: "sweep-comment".to_string(),
                        expected_generation: generation,
                    },
                )
                .await
                .map(|_| ()),
        );
        for (index, command) in [
            OwnerCommand::Archive,
            OwnerCommand::Pause,
            OwnerCommand::ReleaseSlot,
        ]
        .into_iter()
        .enumerate()
        {
            results.push(
                self.client
                    .control_command(
                        TASK,
                        &OwnerCommandRequest {
                            command,
                            idempotency_key: format!("sweep-command-{index}"),
                            expected_generation: generation,
                            force: false,
                        },
                    )
                    .await
                    .map(|_| ()),
            );
        }
        results.push(
            self.client
                .control_move_task(
                    TASK,
                    &MoveTaskRequest {
                        target: MoveTaskTarget::Top,
                        expected_generation: generation,
                    },
                )
                .await
                .map(|_| ()),
        );
        results
            .into_iter()
            .filter_map(Result::err)
            .map(|error| error.to_string())
            .collect()
    }
}

#[tokio::test]
async fn the_cli_texts_of_a_task_in_each_state_are_english() {
    let fx = Fixture::new().await;
    let mut texts = Vec::new();

    fx.create_task().await;
    texts.extend(fx.task_texts().await);
    texts.extend(fx.refusals().await);

    let lease = fx.start();
    texts.extend(fx.task_texts().await);
    let running_refusals = fx.refusals().await;
    assert!(
        !running_refusals.is_empty(),
        "a running task refuses some commands"
    );
    texts.extend(running_refusals);

    fx.report(&lease, Observation::WorkloadLost { state_known: true });
    texts.extend(fx.task_texts().await);
    texts.extend(fx.refusals().await);

    let polish: Vec<&String> = texts.iter().filter(|text| is_polish(text)).collect();
    assert!(
        polish.is_empty(),
        "Polish text in the CLI output: {polish:#?}"
    );
}

/// `narsor-cli egress ARGS…` on the served control plane: what it prints
/// or the message it fails with.
async fn egress_text(client: &ApiClient, args: &[&str]) -> String {
    let argv = ["narsor-cli", "egress"].iter().chain(args);
    let Command::Egress { command } = Cli::try_parse_from(argv).unwrap().command else {
        panic!("an egress command");
    };
    match egress::operate(client, command, Utc::now).await {
        Ok(text) => text,
        Err(error) => error.message,
    }
}

#[tokio::test]
async fn the_egress_texts_are_english() {
    let fx = Fixture::new().await;
    let mut texts = Vec::new();
    for args in [
        &["status"][..],
        &["add", "api.example.com", "10.2.0.0/16:5432"],
        &["add", "not a host"],
        &["remove", "other.example.com"],
        &["off"],
        &["on"],
        &["attempts"],
        &["attempts", "--task", TASK],
    ] {
        texts.push(egress_text(&fx.client, args).await);
    }
    texts.push(egress_text::LOCAL_NOTICE.to_string());
    texts.push(egress_text::REQUIRED_REFUSAL.to_string());

    assert!(
        texts[1].contains("api.example.com:443"),
        "the sweep reads a changed list: {texts:#?}"
    );
    let polish: Vec<&String> = texts.iter().filter(|text| is_polish(text)).collect();
    assert!(
        polish.is_empty(),
        "Polish text in the egress output: {polish:#?}"
    );
}

/// The owner's secret routes of the served control plane; the fixture has
/// no approved catalogue, so it declares no secrets.
struct ServedSecrets<'a>(&'a ApiClient);

impl secret::SecretApi for ServedSecrets<'_> {
    fn control_secrets(&self) -> BoxFuture<'_, Result<SecretsView, ClientError>> {
        Box::pin(self.0.control_secrets())
    }

    fn control_set_secret<'a>(
        &'a self,
        runtime: SecretRuntime,
        name: &'a str,
        value: &'a SecretValue,
    ) -> BoxFuture<'a, Result<SecretChangeView, ClientError>> {
        Box::pin(self.0.control_set_secret(runtime, name, value))
    }

    fn control_remove_secret<'a>(
        &'a self,
        runtime: SecretRuntime,
        name: &'a str,
    ) -> BoxFuture<'a, Result<SecretChangeView, ClientError>> {
        Box::pin(self.0.control_remove_secret(runtime, name))
    }

    fn declared_secrets(&self) -> BoxFuture<'_, Result<Vec<DeclaredSecret>, String>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

/// `narsor-cli secret ARGS…` on the served control plane with `stdin`:
/// what it prints or the message it fails with.
async fn secret_text(client: &ApiClient, args: &[&str], stdin: &[u8]) -> String {
    let argv = ["narsor-cli", "secret"].iter().chain(args);
    let Command::Secret { command } = Cli::try_parse_from(argv).unwrap().command else {
        panic!("a secret command");
    };
    match secret::operate(&ServedSecrets(client), command, &mut &stdin[..]).await {
        Ok(text) => text,
        Err(error) => error.message,
    }
}

#[tokio::test]
async fn the_secret_texts_are_english() {
    let fx = Fixture::new().await;
    let mut texts = Vec::new();
    for (args, stdin) in [
        (&["list"][..], &b""[..]),
        (&["set", "gh", "--runtime", "runner"], b"value\n"),
        (&["set", "gh", "--runtime", "automation"], b""),
        (&["set", "not a name", "--runtime", "runner"], b"value"),
        (&["remove", "gh", "--runtime", "runner"], b""),
    ] {
        texts.push(secret_text(&fx.client, args, stdin).await);
    }

    assert!(
        texts[1].contains("was not stored"),
        "the sweep reads a server refusal: {texts:#?}"
    );
    let polish: Vec<&String> = texts.iter().filter(|text| is_polish(text)).collect();
    assert!(
        polish.is_empty(),
        "Polish text in the secret output: {polish:#?}"
    );
}

/// A fetcher whose every fetch fails, as a repository that is gone does.
struct GoneRepository;

impl SetFetcher for GoneRepository {
    fn fetch(
        &self,
        _url: &str,
        _git_ref: Option<&str>,
        _target: &std::path::Path,
    ) -> Result<String, FetchError> {
        Err(FetchError::Refused(
            "the repository was not found".to_string(),
        ))
    }
}

#[test]
fn the_catalog_set_problems_are_english() {
    let root = std::env::temp_dir().join(format!("narsor-sweep-sets-{}", uuid::Uuid::new_v4()));
    let read = ReadRegistrations::parse(
        "sets:\n  team:\n    url: https://git.example.com/team/sets.git\n    \
         file: narsor-set.yaml\n  ops:\n    url: https://git.example.com/ops/sets.git\n    \
         file: ../narsor-set.yaml\n  Bad_Prefix:\n    url: http://localhost/x.git\n    \
         file: narsor-set.yaml\n",
    );
    let sync = SetSync::new(&root, Arc::new(GoneRepository));
    let team = read.usable().next().expect("a set without a problem");
    let failed = sync.sync_one(team, Utc::now()).unwrap_err();
    let _ = fs::remove_dir_all(&root);

    let texts: Vec<String> = read.problems.iter().chain(&failed).cloned().collect();
    assert!(
        !failed.is_empty() && read.problems.len() >= 2,
        "the sweep reads sets with problems: {texts:?}"
    );
    let polish: Vec<&String> = texts.iter().filter(|text| is_polish(text)).collect();
    assert!(
        polish.is_empty(),
        "Polish text about the catalog sets: {polish:#?}"
    );
}

#[test]
fn there_is_no_language_option_and_no_language_setting() {
    let error = Cli::try_parse_from(["narsor-cli", "--lang", "pl", "task", "list"])
        .expect_err("the flag does not exist");
    assert_eq!(error.kind(), clap::error::ErrorKind::UnknownArgument);

    let errors = file::parse(
        std::path::Path::new("/etc/narsor/config.yaml"),
        "global:\n  language: pl\n",
        &Scope::ALL,
    )
    .into_result()
    .expect_err("the key is unknown");
    assert!(
        errors
            .iter()
            .any(|error| error.key() == Some("global.language")),
        "{errors:?}"
    );
}
