//! `narsor-cli harness-profile edit`: edits the harness profile Secret of a
//! Kubernetes backend on the user's own computer (R15-R17, KTD7).
//!
//! The Secret is read and written with the user's own `kubectl` and kube
//! credentials (the namespace `admin` role allows it); the controller has
//! no right to it and never runs a harness. The session lays the Secret's
//! files out in a private directory ([`session::EditSession`]), runs Claude
//! Code on it in this terminal, and, once Claude Code is closed, shows what
//! changed and writes the changed keys back. Task Pods take the new profile
//! at their next start.

pub mod kubectl;
pub mod session;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use clap::{Args, Subcommand};
use narsor_protocol::harness::{display_name, CLAUDE_CODE};
use narsor_shared::config::CLAUDE_CONFIG_DIR_ENV;
use narsor_shared::dns_name::{is_dns_label, is_dns_subdomain};
use serde_json::{json, Value};

use self::kubectl::Kubectl;
use self::session::{printable, stored_profile_warnings, EditSession, ProfileChanges};
use crate::cli::commands::CliError;

/// The variables of this process's environment the harness inherits: what
/// a terminal program needs, and how this computer reaches the network (a
/// proxy, its own certificate authorities) so the login works behind a
/// corporate proxy. Nothing else: no API key, no kube credentials.
const HARNESS_ENVS: [&str; 16] = [
    "PATH",
    "TERM",
    "COLORTERM",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TZ",
    "HTTPS_PROXY",
    "https_proxy",
    "HTTP_PROXY",
    "http_proxy",
    "NO_PROXY",
    "no_proxy",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "NODE_EXTRA_CA_CERTS",
];

/// What `harness-profile` can do.
#[derive(Debug, Clone, Subcommand)]
pub enum HarnessProfileCommand {
    /// Edits the harness profile Secret in Claude Code on this computer,
    /// then saves the changed files with your own kubectl.
    Edit(HarnessProfileEditArgs),
}

/// Arguments of `narsor-cli harness-profile edit`.
#[derive(Debug, Clone, Args)]
pub struct HarnessProfileEditArgs {
    /// The profile Secret: the backend's `claude_profile_secret`. Its keys
    /// are the file names of Claude's configuration directory.
    #[arg(long, value_name = "NAME")]
    pub secret: String,
    /// The namespace of the Secret (default: the kubectl context's).
    #[arg(long, value_name = "NAMESPACE")]
    pub namespace: Option<String>,
    /// The kubeconfig context to use (default: the current one).
    #[arg(long, value_name = "CONTEXT")]
    pub context: Option<String>,
    /// The kubectl program.
    #[arg(long, default_value = "kubectl", value_name = "PROGRAM")]
    pub kubectl: PathBuf,
    /// The Claude Code program to run.
    #[arg(long, default_value = "claude", value_name = "PROGRAM")]
    pub claude_command: PathBuf,
    /// Where the session directory is created (default: the system's
    /// temporary directory).
    #[arg(long, value_name = "DIRECTORY")]
    pub session_parent: Option<PathBuf>,
    /// Save the changes without asking. Changes that make Claude Code run
    /// programs are never saved this way.
    #[arg(long)]
    pub yes: bool,
    /// Start Claude Code on a stored profile that makes it run programs
    /// (hooks, MCP servers, plugins, skills, agents, commands, CLAUDE.md…)
    /// without asking first. Without it such a profile needs an
    /// interactive yes; `--yes` does not answer that question.
    #[arg(long)]
    pub trust_stored_profile: bool,
}

/// `narsor-cli harness-profile <command>`.
pub async fn harness_profile(command: HarnessProfileCommand) -> Result<(), CliError> {
    match command {
        HarnessProfileCommand::Edit(args) => edit(args).await,
    }
}

/// One edit session, asking questions on this terminal.
pub async fn edit(args: HarnessProfileEditArgs) -> Result<(), CliError> {
    edit_with(args, confirm).await
}

/// One edit session; `confirm` asks the user a yes/no question.
pub async fn edit_with(
    args: HarnessProfileEditArgs,
    confirm: impl FnMut(&str) -> Result<bool, CliError>,
) -> Result<(), CliError> {
    let environment: BTreeMap<String, String> = std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .collect();
    edit_with_environment(args, &environment, confirm).await
}

/// [`edit_with`] with `environment` in place of this process's: the
/// harness inherits only [`HARNESS_ENVS`] of it.
pub async fn edit_with_environment(
    args: HarnessProfileEditArgs,
    environment: &BTreeMap<String, String>,
    mut confirm: impl FnMut(&str) -> Result<bool, CliError>,
) -> Result<(), CliError> {
    let started = std::time::SystemTime::now();
    if let Some(namespace) = &args.namespace {
        check_namespace(namespace, "--namespace")?;
    }
    let secret_name = args.secret.clone();
    if !is_dns_subdomain(&secret_name) {
        return Err(CliError::usage(format!(
            "--secret {secret_name:?} is not a Secret name"
        )));
    }
    let kubectl = Kubectl {
        program: args.kubectl.clone(),
        context: args.context.clone(),
        namespace: args.namespace.clone(),
    };
    let stored = kubectl.get("secret", &secret_name)?;
    let current = match &stored {
        Some(secret) => secret_data(secret, &secret_name)?,
        None => BTreeMap::new(),
    };
    // Claude Code runs this computer's programs as the stored profile says:
    // a profile that makes it run anything starts only once the user has
    // seen that and agreed. `--yes` is about saving, not about this.
    let stored_warnings = stored_profile_warnings(&current);
    if !stored_warnings.is_empty() {
        for warning in &stored_warnings {
            eprintln!("WARNING: {warning}");
        }
        if !args.trust_stored_profile
            && !confirm(&format!(
                "The profile in Secret '{secret_name}' makes {} run programs on this computer \
                 (see the warnings). Start it? [y/N] ",
                display_name(CLAUDE_CODE)
            ))?
        {
            return Err(CliError::usage(
                "not started: the stored profile makes Claude Code run programs; confirm it, or \
                 pass --trust-stored-profile if you trust it",
            ));
        }
    }
    let parent = args
        .session_parent
        .clone()
        .unwrap_or_else(std::env::temp_dir);
    // A session an earlier edit could not remove (killed, power lost) still
    // holds a login: remove it before laying out a new one.
    let removed = session::remove_leftover_sessions(&parent, started);
    if removed > 0 {
        eprintln!("Removed {removed} session(s) an earlier edit left behind.");
    }
    let session = EditSession::open(&parent, &current).map_err(CliError::failure)?;

    let claude_code = display_name(CLAUDE_CODE);
    eprintln!(
        "Starting {claude_code} on the profile of Secret '{secret_name}'. Close it to continue."
    );
    let status = run_claude(&args.claude_command, &session, environment).await?;
    if !status.success() {
        eprintln!("{claude_code} exited with {status}; its changes can still be saved.");
    }
    let changes = session.changes(&current).map_err(CliError::failure)?;
    let executing = report_changes(&changes, &current);
    if changes.is_empty() {
        eprintln!("Nothing to save.");
        return Ok(());
    }
    // A change that makes Claude Code run something — in every task — is
    // never saved unseen: `--yes` does not cover it.
    if args.yes && executing {
        return Err(CliError::usage(
            "the changes need review (see the warnings); save them without --yes",
        ));
    }
    if !args.yes && !confirm(&format!("Save to Secret '{secret_name}'? [y/N] "))? {
        eprintln!("Not saved.");
        return Ok(());
    }
    match stored {
        Some(secret) => kubectl.replace(&updated_secret(secret, &changes.updated))?,
        None => kubectl.create(&new_secret(&secret_name, &changes.updated))?,
    }
    eprintln!(
        "Saved {} key(s) to Secret '{secret_name}'; task Pods take it at their next start.",
        changes.updated.len()
    );
    Ok(())
}

fn check_namespace(namespace: &str, field: &str) -> Result<(), CliError> {
    if is_dns_label(namespace) {
        Ok(())
    } else {
        Err(CliError::usage(format!(
            "{field} {namespace:?} is not a Kubernetes namespace name"
        )))
    }
}

/// The Secret's data, key by key. Errors never carry its values.
fn secret_data(secret: &Value, name: &str) -> Result<BTreeMap<String, Vec<u8>>, CliError> {
    let mut data = BTreeMap::new();
    for (key, value) in secret
        .get("data")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
    {
        let bytes = value
            .as_str()
            .and_then(|encoded| {
                base64::engine::general_purpose::STANDARD
                    .decode(encoded)
                    .ok()
            })
            .ok_or_else(|| {
                CliError::failure(format!("Secret '{name}': key '{key}' is not valid base64"))
            })?;
        data.insert(key.clone(), bytes);
    }
    Ok(data)
}

/// `secret` with the `updated` keys replaced and every other key kept. It
/// carries no `resourceVersion`: an external change made meanwhile is
/// overwritten, the last write wins (R16, KTD7).
fn updated_secret(mut secret: Value, updated: &BTreeMap<String, Vec<u8>>) -> Value {
    if let Some(metadata) = secret.get_mut("metadata").and_then(Value::as_object_mut) {
        metadata.remove("resourceVersion");
    }
    if !secret.get("data").is_some_and(Value::is_object) {
        secret["data"] = Value::Object(serde_json::Map::new());
    }
    for (key, bytes) in updated {
        secret["data"][key] =
            Value::String(base64::engine::general_purpose::STANDARD.encode(bytes));
    }
    secret
}

/// A new profile Secret holding `data`.
fn new_secret(name: &str, data: &BTreeMap<String, Vec<u8>>) -> Value {
    let data: serde_json::Map<String, Value> = data
        .iter()
        .map(|(key, bytes)| {
            let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
            (key.clone(), Value::String(encoded))
        })
        .collect();
    json!({
        "apiVersion": "v1",
        "kind": "Secret",
        "type": "Opaque",
        "metadata": { "name": name },
        "data": data,
    })
}

/// Runs Claude Code on the session in this terminal, with only the
/// session's directories and no API key, until the user closes it.
async fn run_claude(
    program: &Path,
    session: &EditSession,
    environment: &BTreeMap<String, String>,
) -> Result<std::process::ExitStatus, CliError> {
    use tokio::signal::unix::{signal, SignalKind};

    let handle = |kind: SignalKind, name: &str| {
        signal(kind).map_err(|error| CliError::failure(format!("cannot handle {name}: {error}")))
    };
    // Ctrl-C belongs to Claude Code: without a handler of its own, this
    // process would die with it and leave the session's login on disk.
    let _interrupt = handle(SignalKind::interrupt(), "Ctrl-C")?;
    // A SIGTERM or SIGHUP (a closed terminal) ends the harness and the
    // session: the caller drops it, so its login does not stay on disk.
    let mut terminate = handle(SignalKind::terminate(), "SIGTERM")?;
    let mut hangup = handle(SignalKind::hangup(), "SIGHUP")?;
    // Nothing of this process's environment but the terminal's and the
    // network's: no API key, no NARSOR_* setting, no kube credentials.
    let mut command = tokio::process::Command::new(program);
    command
        .env_clear()
        .envs(
            HARNESS_ENVS
                .iter()
                .filter_map(|name| environment.get(*name).map(|value| (*name, value))),
        )
        .env(CLAUDE_CONFIG_DIR_ENV, session.config_dir())
        .env("HOME", session.home_dir())
        .current_dir(session.home_dir())
        .kill_on_drop(true);
    let mut child = command.spawn().map_err(|error| {
        CliError::failure(format!("cannot start {}: {error}", program.display()))
    })?;
    let signal = tokio::select! {
        status = child.wait() => {
            return status.map_err(|error| CliError::failure(error.to_string()));
        }
        _ = terminate.recv() => "SIGTERM",
        _ = hangup.recv() => "SIGHUP",
    };
    let _ = child.start_kill();
    let _ = child.wait().await;
    Err(CliError::failure(format!(
        "ended by {signal}: {} was stopped and nothing was saved",
        display_name(CLAUDE_CODE)
    )))
}

/// Shows the user what saving would write: a diff per changed key (the
/// login's content hidden), warnings for changes that make Claude Code run
/// programs, and what cannot be saved. Returns whether there was such a
/// warning.
fn report_changes(changes: &ProfileChanges, current: &BTreeMap<String, Vec<u8>>) -> bool {
    let reviews = changes.review(current);
    for review in &reviews {
        eprintln!("changed: {}", printable(&review.key));
        eprint!("{}", review.diff);
    }
    for file in &changes.missing {
        let file = printable(file);
        eprintln!("removed: {file} — kept in the Secret; delete its key with kubectl");
    }
    for path in &changes.unstorable {
        let path = printable(path);
        eprintln!(
            "not saved: {path} — the Secret holds only files at the top of the configuration \
             directory"
        );
    }
    // Warnings last, so that nothing printed after them pushes them away.
    for review in &reviews {
        for warning in &review.warnings {
            eprintln!("WARNING: {warning}");
        }
    }
    reviews.iter().any(|review| !review.warnings.is_empty())
}

fn confirm(prompt: &str) -> Result<bool, CliError> {
    use std::io::Write as _;
    eprint!("{prompt}");
    let _ = std::io::stderr().flush();
    let mut answer = String::new();
    std::io::stdin()
        .read_line(&mut answer)
        .map_err(|error| CliError::failure(format!("cannot read the answer: {error}")))?;
    Ok(matches!(answer.trim(), "y" | "Y" | "yes"))
}
