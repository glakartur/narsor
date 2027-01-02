//! `narsor-cli secret …`: the owner's secrets, through the server that the
//! client uses.
//!
//! | command | what |
//! | --- | --- |
//! | `secret set NAME --runtime R` | stores the value on stdin for the tasks (`runner`) or the automations |
//! | `secret remove NAME --runtime R` | removes the value; a name with no value is no error |
//! | `secret list [--json]`, `secret` | the secrets the active catalogue declares, whether each has a value, and the stored names it does not declare |
//!
//! The server sends a write to the store of its backend: a key of a Secret of
//! the namespace on Kubernetes, the token store of the local controller, or
//! the server's directory of the automations' secrets. `narsor-cli` never
//! writes a file and never runs `narsor-controller` for it. The value comes
//! from stdin only and is in no argument, output or error.

use std::io::{IsTerminal as _, Read};
use std::path::Path;

use clap::Subcommand;
use futures::future::BoxFuture;
use narsor_catalog_client::{CatalogueClient, ClientOptions, DeclaredSecret};
use narsor_protocol::controller::{
    RuntimeKind, SecretChangeView, SecretRuntime, SecretValue, SecretsView, MAX_SECRET_VALUE_BYTES,
};
use narsor_protocol::identifier::is_reference_name;
use narsor_shared::secret_files::value_from_input;
use serde::Serialize;

use super::commands::{CliError, Result};
use super::remote::failure;
use super::task_text::safe_json_output;
use crate::api::{ApiClient, ClientError, ServerTarget};
use crate::config::{Flags, Resolved};
use crate::domain::without_unsafe_chars;

/// The values of `--runtime`, as the help and a usage error name them.
const RUNTIMES: &str = "runner|automation";

/// What `narsor-cli secret` can be asked to do. Without a subcommand it
/// lists.
#[derive(Debug, Subcommand)]
pub enum SecretCommand {
    /// Stores a secret for the tasks or for the automations, replacing an
    /// earlier value. The two values of one name are separate. The server
    /// keeps it in the store of its backend.
    ///
    /// The value is read from stdin, never from the command line; one
    /// trailing newline is dropped. Give it from a file or a pipe:
    ///
    ///   narsor-cli secret set gitlab-token --runtime runner < token.txt
    ///
    ///   pass show gitlab | narsor-cli secret set gitlab-token --runtime automation
    Set {
        /// The secret's name, as a component, a profile, a repository or an
        /// automation names it.
        #[arg(value_name = "NAME")]
        name: String,
        /// Who gets the value: `runner` (tasks) or `automation` (automation
        /// scripts).
        #[arg(long, value_name = RUNTIMES)]
        runtime: RuntimeKind,
    },

    /// Removes the value of a secret. A name with no value is no error.
    Remove {
        /// The secret's name.
        #[arg(value_name = "NAME")]
        name: String,
        /// Whose value: `runner` (tasks) or `automation` (automation
        /// scripts).
        #[arg(long, value_name = RUNTIMES)]
        runtime: RuntimeKind,
    },

    /// Lists the secrets that the active catalogue declares, whether each
    /// has a value, and the stored names that it does not declare. Never a
    /// value.
    List {
        /// Print the list as JSON instead.
        #[arg(long)]
        json: bool,
    },
}

/// Runs one `narsor-cli secret` command.
pub async fn secret(
    command: Option<SecretCommand>,
    target: &ServerTarget,
    config: &Resolved,
    state: &Path,
    flags: &Flags,
) -> Result<()> {
    let api = super::remote::client(target, state, flags).await?;
    let catalogue = CatalogueClient::new(ClientOptions::of(
        config,
        target.server.as_deref(),
        std::sync::Arc::new(api.clone()),
    ));
    let instance = Instance { api, catalogue };
    if let Some(SecretCommand::Set { name, runtime }) = &command {
        // After the connection: the owner does not type a value for a
        // server that cannot be reached.
        if std::io::stdin().is_terminal() {
            eprintln!(
                "Type the value of '{}', then Enter and Ctrl-D. It shows as you type; to keep it \
                 off the screen, use `narsor-cli secret set {} --runtime {runtime} < file` or a \
                 pipe.",
                without_unsafe_chars(name),
                without_unsafe_chars(name),
            );
        }
    }
    let output = operate(&instance, command, &mut std::io::stdin().lock()).await?;
    print!("{output}");
    Ok(())
}

/// The owner's secret routes and the declared secrets of the active
/// catalogue, as the commands use them: the API and catalogue clients in
/// `narsor-cli`, a fake in tests.
pub trait SecretApi: Send + Sync {
    /// The names that the stores hold.
    fn control_secrets(&self) -> BoxFuture<'_, std::result::Result<SecretsView, ClientError>>;

    /// Stores `value` as `name` of `runtime`.
    fn control_set_secret<'a>(
        &'a self,
        runtime: SecretRuntime,
        name: &'a str,
        value: &'a SecretValue,
    ) -> BoxFuture<'a, std::result::Result<SecretChangeView, ClientError>>;

    /// Removes the value of `name` of `runtime`.
    fn control_remove_secret<'a>(
        &'a self,
        runtime: SecretRuntime,
        name: &'a str,
    ) -> BoxFuture<'a, std::result::Result<SecretChangeView, ClientError>>;

    /// The secrets that the active catalogue declares; the error is a text
    /// safe to show.
    fn declared_secrets(&self) -> BoxFuture<'_, std::result::Result<Vec<DeclaredSecret>, String>>;
}

/// The instance that `narsor-cli` talks to.
pub(super) struct Instance {
    api: ApiClient,
    catalogue: CatalogueClient,
}

impl Instance {
    pub(super) fn new(api: ApiClient, catalogue: CatalogueClient) -> Self {
        Self { api, catalogue }
    }
}

impl SecretApi for Instance {
    fn control_secrets(&self) -> BoxFuture<'_, std::result::Result<SecretsView, ClientError>> {
        Box::pin(self.api.control_secrets())
    }

    fn control_set_secret<'a>(
        &'a self,
        runtime: SecretRuntime,
        name: &'a str,
        value: &'a SecretValue,
    ) -> BoxFuture<'a, std::result::Result<SecretChangeView, ClientError>> {
        Box::pin(self.api.control_set_secret(runtime, name, value))
    }

    fn control_remove_secret<'a>(
        &'a self,
        runtime: SecretRuntime,
        name: &'a str,
    ) -> BoxFuture<'a, std::result::Result<SecretChangeView, ClientError>> {
        Box::pin(self.api.control_remove_secret(runtime, name))
    }

    fn declared_secrets(&self) -> BoxFuture<'_, std::result::Result<Vec<DeclaredSecret>, String>> {
        Box::pin(async {
            self.catalogue
                .declared_secrets()
                .await
                .map_err(|error| error.to_string())
        })
    }
}

/// Runs one secret command on `api` and returns what it prints. `set` reads
/// the value from `input`; a missing subcommand lists.
pub async fn operate<A: SecretApi + ?Sized>(
    api: &A,
    command: Option<SecretCommand>,
    input: &mut dyn Read,
) -> Result<String> {
    match command.unwrap_or(SecretCommand::List { json: false }) {
        SecretCommand::Set { name, runtime } => {
            let name = checked_name(&name)?;
            let value = read_value(&name, input)?;
            let runtime = secret_runtime(runtime);
            let change = api
                .control_set_secret(runtime, &name, &value)
                .await
                .map_err(|error| not_changed(&name, "stored", error))?;
            Ok(format!(
                "Stored secret '{name}' for the {} in {}.\nA task or an automation run gets the \
                 new value when it starts next; one that runs now keeps the value it started \
                 with.\n",
                for_whom(change.runtime),
                without_unsafe_chars(&change.store),
            ))
        }
        SecretCommand::Remove { name, runtime } => {
            let name = checked_name(&name)?;
            let change = api
                .control_remove_secret(secret_runtime(runtime), &name)
                .await
                .map_err(|error| not_changed(&name, "removed", error))?;
            Ok(format!(
                "Removed secret '{name}' for the {} from {}.\n",
                for_whom(change.runtime),
                without_unsafe_chars(&change.store),
            ))
        }
        SecretCommand::List { json } => {
            let view = api
                .control_secrets()
                .await
                .map_err(|error| failure("Could not list the secrets", error))?;
            let declared = api.declared_secrets().await;
            let listing = Listing::of(&view, declared);
            if json {
                return safe_json_output(&listing);
            }
            Ok(listing.text())
        }
    }
}

/// `name` when it can be a secret name; a usage error before anything is
/// read or sent.
fn checked_name(name: &str) -> Result<String> {
    if is_reference_name(name) {
        return Ok(name.to_string());
    }
    Err(CliError::usage(format!(
        "'{}' is not a secret name: use letters, digits, '-', '_' and '.', not starting with '.'",
        without_unsafe_chars(name)
    )))
}

/// The value on `input`, without one trailing newline. An empty, too long
/// or non-UTF-8 value is a usage error; its text never quotes the input.
fn read_value(name: &str, input: &mut dyn Read) -> Result<SecretValue> {
    let mut bytes = Vec::new();
    input
        .take(MAX_SECRET_VALUE_BYTES as u64 + 2)
        .read_to_end(&mut bytes)
        .map_err(|error| {
            CliError::failure(format!(
                "narsor-cli: secret '{name}' was not stored: cannot read stdin: {error}"
            ))
        })?;
    let refused =
        |why: String| CliError::usage(format!("narsor-cli: secret '{name}' was not stored: {why}"));
    let text =
        String::from_utf8(bytes).map_err(|_| refused("the value is not UTF-8 text".into()))?;
    let value = value_from_input(&text);
    if value.is_empty() {
        return Err(refused("the value on stdin is empty".into()));
    }
    if value.len() > MAX_SECRET_VALUE_BYTES {
        return Err(refused(format!(
            "the value is longer than {} KiB",
            MAX_SECRET_VALUE_BYTES / 1024
        )));
    }
    Ok(SecretValue::new(value))
}

fn secret_runtime(runtime: RuntimeKind) -> SecretRuntime {
    match runtime {
        RuntimeKind::Runner => SecretRuntime::Runner,
        RuntimeKind::Automation => SecretRuntime::Automation,
    }
}

fn for_whom(runtime: SecretRuntime) -> &'static str {
    match runtime {
        SecretRuntime::Runner => "tasks",
        SecretRuntime::Automation => "automations",
    }
}

/// The failure of a write that did not happen. The server's text says why;
/// a refusal of the store also names the command that does it by hand.
fn not_changed(name: &str, done: &str, error: ClientError) -> CliError {
    let what = format!("narsor-cli: secret '{name}' was not {done}");
    match error {
        ClientError::Refused { message, .. } | ClientError::Request { message, .. } => {
            CliError::failure(format!("{what}: {}", without_unsafe_text(&message)))
        }
        other => failure(&what, other),
    }
}

/// `text` with unsafe characters dropped line by line: the `kubectl`
/// commands of a refusal keep their own lines.
fn without_unsafe_text(text: &str) -> String {
    text.lines()
        .map(without_unsafe_chars)
        .collect::<Vec<_>>()
        .join("\n")
}

/// What `secret list` shows.
#[derive(Debug, Serialize)]
struct Listing {
    declared: Vec<DeclaredRow>,
    undeclared: Vec<UndeclaredRow>,
    problems: Vec<String>,
}

#[derive(Debug, Serialize)]
struct DeclaredRow {
    name: String,
    runtime: SecretRuntime,
    /// `None`: the names of its store are not known.
    stored: Option<bool>,
    store: String,
    items: Vec<String>,
}

#[derive(Debug, Serialize)]
struct UndeclaredRow {
    name: String,
    runtime: SecretRuntime,
    store: String,
}

impl Listing {
    fn of(view: &SecretsView, declared: std::result::Result<Vec<DeclaredSecret>, String>) -> Self {
        let store =
            |runtime: SecretRuntime| view.stores.iter().find(|store| store.runtime == runtime);
        let known =
            |runtime: SecretRuntime| store(runtime).is_some_and(|store| store.problem.is_none());
        let label = |runtime: SecretRuntime| {
            store(runtime)
                .map(|store| without_unsafe_chars(&store.store))
                .unwrap_or_default()
        };
        let is_stored = |runtime: SecretRuntime, name: &str| {
            view.stored
                .iter()
                .any(|stored| stored.runtime == runtime && stored.name == name)
        };
        let mut problems: Vec<String> = view
            .stores
            .iter()
            .filter_map(|store| {
                store.problem.as_ref().map(|problem| {
                    format!(
                        "the names for the {} are not known: {}",
                        for_whom(store.runtime),
                        without_unsafe_chars(problem)
                    )
                })
            })
            .collect();
        let declared = declared.unwrap_or_else(|problem| {
            problems.push(format!(
                "the secrets of the active catalogue could not be read: {}",
                without_unsafe_chars(&problem)
            ));
            Vec::new()
        });
        let undeclared = view
            .stored
            .iter()
            .filter(|stored| {
                !declared.iter().any(|secret| {
                    secret.runtime == stored.runtime && secret.name.as_str() == stored.name
                })
            })
            .map(|stored| UndeclaredRow {
                name: without_unsafe_chars(&stored.name),
                runtime: stored.runtime,
                store: label(stored.runtime),
            })
            .collect();
        let declared = declared
            .iter()
            .map(|secret| DeclaredRow {
                name: secret.name.to_string(),
                runtime: secret.runtime,
                stored: known(secret.runtime)
                    .then(|| is_stored(secret.runtime, secret.name.as_str())),
                store: label(secret.runtime),
                items: secret.items.iter().map(ToString::to_string).collect(),
            })
            .collect();
        Self {
            declared,
            undeclared,
            problems,
        }
    }

    fn text(&self) -> String {
        let mut rows: Vec<[String; 5]> = vec![[
            "NAME".into(),
            "RUNTIME".into(),
            "VALUE".into(),
            "STORE".into(),
            "USED BY".into(),
        ]];
        for row in &self.declared {
            let value = match row.stored {
                Some(true) => "yes",
                Some(false) => "no",
                None => "unknown",
            };
            rows.push([
                row.name.clone(),
                row.runtime.as_str().into(),
                value.into(),
                row.store.clone(),
                row.items.join(", "),
            ]);
        }
        let mut out = if self.declared.is_empty() {
            "The active catalogue declares no secrets.\n".to_string()
        } else {
            table(&rows)
        };
        if !self.undeclared.is_empty() {
            out.push_str("\nStored, but not declared by the active catalogue:\n");
            let rows: Vec<[String; 5]> = self
                .undeclared
                .iter()
                .map(|row| {
                    [
                        row.name.clone(),
                        row.runtime.as_str().into(),
                        String::new(),
                        row.store.clone(),
                        String::new(),
                    ]
                })
                .collect();
            out.push_str(&table(&rows));
        }
        for problem in &self.problems {
            out.push_str(&format!("\nNote: {problem}.\n"));
        }
        out
    }
}

/// `rows` as columns two spaces apart, without trailing spaces.
fn table(rows: &[[String; 5]]) -> String {
    let mut widths = [0; 5];
    for row in rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.chars().count());
        }
    }
    rows.iter()
        .map(|row| {
            let line: Vec<String> = row
                .iter()
                .zip(widths)
                .filter(|(_, width)| *width > 0)
                .map(|(cell, width)| format!("{cell:width$}"))
                .collect();
            format!("{}\n", line.join("  ").trim_end())
        })
        .collect()
}
