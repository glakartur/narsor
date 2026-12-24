//! Which chat thread `narsor-cli task conductor chat|history` write to and
//! read, driven through the CLI's task entry point against a stub control
//! plane that records what it is sent.

use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Arc, Mutex};

use axum::extract::{Query, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use clap::Parser;
use narsor::api::{ServerTarget, TokenSource};
use narsor::cli::remote::{task, TaskCommand};
use narsor::cli::{Cli, Command};
use narsor::config::resolve::resolve_with;
use narsor::config::{ConfigCascade, Environment, Flags, Scope};
use narsor_protocol::controller::{
    ChatThreadView, ConductorReadQuery, ConductorReadResponse, ConductorView,
    ExecutionEventsSource, OperatorCommand, OperatorCommandStatus, OperatorCommandView,
    SubmitOperatorCommandRequest, SubmitOperatorCommandResponse,
};

/// What the stub control plane was sent.
#[derive(Default)]
struct Seen {
    commands: Vec<OperatorCommand>,
    reads: Vec<Option<String>>,
}

#[derive(Clone)]
struct Stub {
    threads: Vec<ChatThreadView>,
    seen: Arc<Mutex<Seen>>,
}

fn thread(id: &str) -> ChatThreadView {
    ChatThreadView {
        id: id.to_string(),
        title: String::new(),
        created_at: Utc::now(),
        last_activity: Utc::now(),
    }
}

/// A control plane on a free loopback port for task `task-1`. Its
/// conductor lists `threads`; every operator command is applied at once.
async fn serve(threads: Vec<ChatThreadView>) -> (SocketAddr, Arc<Mutex<Seen>>) {
    let stub = Stub {
        threads,
        seen: Arc::default(),
    };
    let seen = Arc::clone(&stub.seen);
    let app =
        Router::new()
            .route(
                "/control/v1/tasks/task-1/conductor",
                get(
                    |State(stub): State<Stub>, Query(query): Query<ConductorReadQuery>| async move {
                        stub.seen.lock().unwrap().reads.push(query.thread);
                        Json(ConductorReadResponse::Available {
                            conductor: Box::new(ConductorView {
                                threads: stub.threads,
                                ..ConductorView::default()
                            }),
                            source: ExecutionEventsSource::Runner,
                        })
                    },
                ),
            )
            .route(
                "/control/v1/tasks/task-1/operator-commands",
                post(
                    |State(stub): State<Stub>,
                     Json(request): Json<SubmitOperatorCommandRequest>| async move {
                        stub.seen
                            .lock()
                            .unwrap()
                            .commands
                            .push(request.command.clone());
                        Json(SubmitOperatorCommandResponse {
                            command: OperatorCommandView {
                                command_id: "cmd-1".to_string(),
                                command: request.command,
                                status: OperatorCommandStatus::Applied,
                                submitted_at: Utc::now(),
                                updated_at: Utc::now(),
                                detail: None,
                            },
                            replayed: false,
                        })
                    },
                ),
            )
            .with_state(stub);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (address, seen)
}

/// Runs `narsor-cli task conductor <arguments>` against `address`.
async fn run(address: SocketAddr, arguments: &[&str]) -> Result<(), String> {
    let mut argv = vec!["narsor-cli", "task", "conductor"];
    argv.extend_from_slice(arguments);
    let Command::Task { command } = Cli::try_parse_from(argv).expect("arguments parse").command
    else {
        panic!("not a task command");
    };
    let command: TaskCommand = command;
    let target = ServerTarget {
        server: Some(format!("http://{address}")),
        token: Some(TokenSource::Static("token".to_string())),
        ..ServerTarget::default()
    };
    let config = resolve_with(
        &Flags::default(),
        &Environment::new(),
        &ConfigCascade::with_dirs(None, None, None),
        Scope::ALL,
    );
    task(
        command,
        &target,
        None,
        &config,
        Path::new("/nonexistent"),
        &Flags::default(),
    )
    .await
    .map_err(|error| error.message)
}

fn chat(text: &str, thread_id: Option<&str>, new_thread: bool) -> OperatorCommand {
    OperatorCommand::ConductorChat {
        text: text.to_string(),
        thread_id: thread_id.map(str::to_string),
        new_thread,
    }
}

#[tokio::test]
async fn a_message_reaches_the_thread_it_names_and_the_main_thread_without_one() {
    let cases: [(&[&str], OperatorCommand); 3] = [
        (&["chat", "task-1", "hello"], chat("hello", None, false)),
        (
            &["chat", "task-1", "--thread", "t-7", "hello"],
            chat("hello", Some("t-7"), false),
        ),
        (
            &["chat", "task-1", "--new-thread", "--thread", "t-8", "hello"],
            chat("hello", Some("t-8"), true),
        ),
    ];
    for (arguments, expected) in cases {
        let (address, seen) = serve(vec![thread("main"), thread("t-7")]).await;
        run(address, arguments).await.expect("the message is sent");
        assert_eq!(
            seen.lock().unwrap().commands,
            vec![expected],
            "{arguments:?}"
        );
    }
}

#[tokio::test]
async fn a_new_thread_without_an_id_gets_a_fresh_one() {
    let (address, seen) = serve(vec![thread("main")]).await;
    run(address, &["chat", "task-1", "--new-thread", "hello"])
        .await
        .expect("the message is sent");
    let commands = std::mem::take(&mut seen.lock().unwrap().commands);
    let [OperatorCommand::ConductorChat {
        thread_id: Some(id),
        new_thread: true,
        ..
    }] = commands.as_slice()
    else {
        panic!("not one new thread with an id: {commands:?}");
    };
    assert!(!id.is_empty() && id != "main", "{id}");
}

#[tokio::test]
async fn a_runner_without_threads_gets_no_thread_message_and_no_thread_read() {
    for arguments in [
        &["chat", "task-1", "--thread", "t-7", "hello"][..],
        &["chat", "task-1", "--new-thread", "hello"][..],
        &["history", "task-1", "--thread", "t-7"][..],
    ] {
        let (address, seen) = serve(Vec::new()).await;
        let error = run(address, arguments).await.expect_err("refused");
        assert!(error.contains("chat threads"), "{arguments:?}: {error}");
        assert!(seen.lock().unwrap().commands.is_empty(), "{arguments:?}");
    }
}

#[tokio::test]
async fn history_reads_the_thread_it_names_and_the_main_thread_without_one() {
    let (address, seen) = serve(vec![thread("main"), thread("t-7")]).await;
    run(address, &["history", "task-1", "--thread", "t-7"])
        .await
        .expect("read");
    run(address, &["history", "task-1"]).await.expect("read");
    assert_eq!(
        seen.lock().unwrap().reads,
        vec![Some("t-7".to_string()), None]
    );
}

#[tokio::test]
async fn history_of_a_thread_the_runner_does_not_list_fails_instead_of_showing_an_empty_chat() {
    let (address, _) = serve(vec![thread("main"), thread("t-7")]).await;
    let error = run(address, &["history", "task-1", "--thread", "t-9"])
        .await
        .expect_err("an unknown thread is refused");
    assert!(
        error.contains("no chat thread 't-9'") && error.contains("conductor threads task-1"),
        "{error}"
    );
}
