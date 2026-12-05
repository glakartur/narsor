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
use narsor::cli::task_text;
use narsor::cli::Cli;
use narsor_api_client::api::token::TokenSource;
use narsor_api_client::api::{ApiClient, ClientError};
use narsor_engine::config::file;
use narsor_engine::config::Scope;
use narsor_engine::controller_protocol::{
    OwnerCommandRequest, ProtocolService, RefreshEnvironmentRequest,
};
use narsor_engine::domain::{BackendId, TaskId};
use narsor_engine::orchestration::{
    ControlPlane, ControllerReport, LeaseToken, Observation, ObservedSummary, OwnerCommand,
};
use narsor_engine::persistence::ServerStatePaths;
use narsor_protocol::controller::{
    CreateTaskRequest, LaunchRequest, MoveTaskRequest, MoveTaskTarget, SubmitCommentRequest,
    TaskSummary,
};
use narsor_server::api::{start_with_services, ApiHandle, ApiServices};

const TASK: &str = "task-sweep";
const BACKEND: &str = "local";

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

fn is_polish(text: &str) -> bool {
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
        crate::environment_support::local_backend(&state, BACKEND);
        let service = Arc::new(ProtocolService::new(
            ControlPlane::new(ServerStatePaths::new(&state)),
            crate::environment_support::seeded_resolver(&state),
        ));
        let server = start_with_services(
            catalog,
            ApiServices {
                control: Some(Arc::clone(&service)),
                ..ApiServices::default()
            },
        )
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
                backend_id: Some(BACKEND.to_string()),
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
        let backend = BackendId::parse(BACKEND).unwrap();
        let lease = self
            .service
            .control_plane()
            .acquire_lease(&backend, "controller-sweep", Duration::days(1))
            .expect("acquire lease")
            .token();
        self.service.reschedule(&backend);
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
                    workload_present: true,
                    storage_present: true,
                    runner_status: None,
                    detail: None,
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
            .chain(task_text::environment_drift_line(&task))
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
