//! `narsor-cli secret …` through a fake of the owner's secret routes
//! ([`SecretApi`]): the command line is parsed by the real parser and run
//! by [`operate`].

use std::sync::Mutex;

use clap::Parser;
use futures::future::BoxFuture;
use narsor::api::ClientError;
use narsor::cli::secret::{operate, SecretApi, SecretCommand};
use narsor::cli::{Cli, Command};
use narsor_catalog_client::{DeclaredSecret, Shown};
use narsor_protocol::controller::{
    SecretBackend, SecretChangeView, SecretRuntime, SecretStoreView, SecretValue, SecretsView,
    StoredSecretName, MAX_SECRET_VALUE_BYTES,
};

const RUNNER_STORE: &str = "Secret team/narsor-task-secrets";
const AUTOMATION_STORE: &str = "Secret team/narsor-observer-secrets";

/// The owner's routes as a fake: it records every write and answers the
/// next one with `refusal`, if any.
#[derive(Default)]
struct FakeApi {
    stored: Vec<StoredSecretName>,
    declared: Vec<DeclaredSecret>,
    refusal: Mutex<Option<ClientError>>,
    writes: Mutex<Vec<(SecretRuntime, String, String)>>,
}

impl FakeApi {
    fn calls(&self) -> usize {
        self.writes.lock().unwrap().len()
    }
}

impl SecretApi for FakeApi {
    fn control_secrets(&self) -> BoxFuture<'_, Result<SecretsView, ClientError>> {
        let view = SecretsView {
            backend: SecretBackend::Kubernetes,
            stores: vec![
                SecretStoreView {
                    runtime: SecretRuntime::Runner,
                    store: RUNNER_STORE.into(),
                    problem: None,
                },
                SecretStoreView {
                    runtime: SecretRuntime::Automation,
                    store: AUTOMATION_STORE.into(),
                    problem: None,
                },
            ],
            stored: self.stored.clone(),
        };
        Box::pin(async move { Ok(view) })
    }

    fn control_set_secret<'a>(
        &'a self,
        runtime: SecretRuntime,
        name: &'a str,
        value: &'a SecretValue,
    ) -> BoxFuture<'a, Result<SecretChangeView, ClientError>> {
        self.writes
            .lock()
            .unwrap()
            .push((runtime, name.into(), value.expose().into()));
        let answer = match self.refusal.lock().unwrap().take() {
            Some(refusal) => Err(refusal),
            None => Ok(SecretChangeView {
                runtime,
                name: name.into(),
                store: RUNNER_STORE.into(),
            }),
        };
        Box::pin(async move { answer })
    }

    fn control_remove_secret<'a>(
        &'a self,
        runtime: SecretRuntime,
        name: &'a str,
    ) -> BoxFuture<'a, Result<SecretChangeView, ClientError>> {
        self.writes
            .lock()
            .unwrap()
            .push((runtime, name.into(), String::new()));
        let answer = Ok(SecretChangeView {
            runtime,
            name: name.into(),
            store: RUNNER_STORE.into(),
        });
        Box::pin(async move { answer })
    }

    fn declared_secrets(&self) -> BoxFuture<'_, Result<Vec<DeclaredSecret>, String>> {
        let declared = self.declared.clone();
        Box::pin(async move { Ok(declared) })
    }
}

fn stored(runtime: SecretRuntime, name: &str) -> StoredSecretName {
    StoredSecretName {
        runtime,
        name: name.into(),
    }
}

fn declared(runtime: SecretRuntime, name: &str, item: &str) -> DeclaredSecret {
    DeclaredSecret {
        name: Shown::line(name),
        runtime,
        items: vec![Shown::line(item)],
    }
}

/// `narsor-cli <args>` as the real parser reads it.
fn secret_command(args: &[&str]) -> Option<SecretCommand> {
    let cli = Cli::try_parse_from(["narsor-cli"].iter().chain(args)).expect("parses");
    match cli.command {
        Command::Secret { command } => command,
        other => panic!("not a secret command: {other:?}"),
    }
}

async fn run(api: &FakeApi, args: &[&str], stdin: &[u8]) -> Result<String, String> {
    operate(api, secret_command(args), &mut &stdin[..])
        .await
        .map_err(|error| error.message)
}

/// Covers AE1 (client part): the value goes to the server, once, without
/// its trailing newline, and nothing is written on this computer.
#[tokio::test]
async fn set_sends_stdin_to_the_server_and_says_where_it_is_kept() {
    let api = FakeApi::default();

    let output = run(
        &api,
        &["secret", "set", "gitlab-token", "--runtime", "runner"],
        b"v\n",
    )
    .await
    .expect("stored");

    assert_eq!(
        *api.writes.lock().unwrap(),
        vec![(SecretRuntime::Runner, "gitlab-token".into(), "v".into())]
    );
    assert!(
        output.contains(&format!(
            "Stored secret 'gitlab-token' for the tasks in {RUNNER_STORE}."
        )),
        "{output}"
    );
    assert!(output.contains("starts"), "{output}");
}

/// Covers AE3 (client part).
#[tokio::test]
async fn list_shows_declared_secrets_with_value_state_and_undeclared_names() {
    let api = FakeApi {
        stored: vec![
            stored(SecretRuntime::Runner, "gh"),
            stored(SecretRuntime::Runner, "old"),
        ],
        declared: vec![
            declared(SecretRuntime::Runner, "gh", "component api"),
            declared(SecretRuntime::Automation, "npm", "automation publish"),
        ],
        ..FakeApi::default()
    };

    let output = run(&api, &["secret", "list"], b"").await.expect("listed");
    let row = |name: &str| {
        output
            .lines()
            .find(|line| line.split_whitespace().next() == Some(name))
            .unwrap_or_else(|| panic!("no row {name}: {output}"))
            .split_whitespace()
            .collect::<Vec<_>>()
    };
    assert_eq!(&row("gh")[..3], ["gh", "runner", "yes"], "{output}");
    assert_eq!(&row("npm")[..3], ["npm", "automation", "no"], "{output}");
    let (_, undeclared) = output.split_once("not declared").expect(&output);
    assert!(undeclared.contains("old"), "{output}");

    let json = run(&api, &["secret", "list", "--json"], b"")
        .await
        .expect("listed");
    let json: serde_json::Value = serde_json::from_str(&json).expect("JSON");
    assert_eq!(json["declared"][0]["name"], "gh");
    assert_eq!(json["declared"][0]["stored"], true);
    assert_eq!(json["declared"][1]["stored"], false);
    assert_eq!(json["undeclared"][0]["name"], "old");
    assert!(!json.to_string().contains("\"value\""), "{json}");
}

/// Covers AE5 (client part): the refusal names the command that stores the
/// key by hand, and the command fails.
#[tokio::test]
async fn a_refused_write_prints_the_kubectl_command_and_fails() {
    let api = FakeApi {
        refusal: Mutex::new(Some(ClientError::Refused {
            code: "secret_refused".into(),
            message: "the controller has no right to write the Secret; nothing changed\n\
                      kubectl -n team patch secret narsor-task-secrets"
                .into(),
        })),
        ..FakeApi::default()
    };

    let error = run(
        &api,
        &["secret", "set", "gh", "--runtime", "runner"],
        b"MARKER-value",
    )
    .await
    .unwrap_err();

    assert!(
        error.contains("kubectl -n team patch secret narsor-task-secrets"),
        "{error}"
    );
    assert!(error.contains("not stored"), "{error}");
    assert!(!error.contains("MARKER-value"), "{error}");
}

#[tokio::test]
async fn an_empty_or_oversized_value_is_refused_before_the_server_is_called() {
    let oversized = vec![b'x'; MAX_SECRET_VALUE_BYTES + 1];
    for stdin in [&b""[..], &b"\n"[..], &oversized[..]] {
        let api = FakeApi::default();

        let error = run(&api, &["secret", "set", "gh", "--runtime", "runner"], stdin)
            .await
            .unwrap_err();

        assert!(error.contains("not stored"), "{error}");
        assert_eq!(api.calls(), 0);
    }
}

#[tokio::test]
async fn bare_secret_lists() {
    let api = FakeApi {
        stored: vec![stored(SecretRuntime::Runner, "gh")],
        ..FakeApi::default()
    };

    let bare = run(&api, &["secret"], b"").await.expect("listed");

    assert_eq!(bare, run(&api, &["secret", "list"], b"").await.unwrap());
    assert!(bare.contains("gh"), "{bare}");
}
