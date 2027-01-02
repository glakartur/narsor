//! `narsor-cli catalog set …`: adds and changes one catalog set in
//! `catalog-sets.yaml`, with the checks and the writer of the set editor of
//! the TUI and the web UI ([`narsor_catalog_client`]).
//!
//! | command | what |
//! | --- | --- |
//! | `set add PREFIX --url U --file F [--ref R] [--credential N]… [--local-file C.S=P]…` | registers a new set |
//! | `set edit PREFIX [same options] [--no-ref] [--no-credential N]… [--no-local-file C.S]…` | changes a registered set; what is not given stays |
//! | `set show PREFIX [--json]` | the entry, the slots with their paths, and the secrets with their state; never a value |
//!
//! `add` and `edit` read the set file first, as the editor does. In a
//! terminal they ask the consent for the fetch, the one that `catalog check`
//! asks. Without a terminal and without the consent they save after the checks
//! that need no read, and say that the slots were not read. A refusal writes
//! nothing, names the field and exits with a code that is not 0. Neither
//! command approves anything, and neither takes a secret value: that is
//! `narsor-cli secret set`.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::{self};

use clap::{Args, Subcommand};
use narsor_catalog_client::{
    CatalogueClient, Error, OpenedSet, Prompts, SetForm, SetPreview, SetRead, Waiting,
};
use narsor_protocol::controller::SecretRuntime;
use serde::Serialize;

use super::catalog::{cli_error, Terminal};
use super::catalog_text as text;
use super::commands::{CliError, Result};
use super::secret::SecretApi;
use super::task_text::safe_json_output;

/// What `narsor-cli catalog set` can be asked to do.
#[derive(Debug, Subcommand)]
pub enum SetCommand {
    /// Registers a new catalog set in your `catalog-sets.yaml`. It reads the
    /// set file first, and asks before the first fetch of a repository. The
    /// set is not approved: `catalog check` and `catalog approve` do that.
    Add(AddArgs),

    /// Changes a registered set. What you do not give stays as it is.
    Edit(EditArgs),

    /// Shows a registered set: its entry, the slots that its components
    /// declare with the local path of each, and its secrets with whether each
    /// has a value. Never a value.
    Show(ShowArgs),
}

/// The slot `COMPONENT.SLOT` of a component of a set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotName {
    pub component: String,
    pub slot: String,
}

/// The local path of a slot: `COMPONENT.SLOT=PATH`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalFile {
    pub slot: SlotName,
    pub path: String,
}

fn parse_slot(value: &str) -> std::result::Result<SlotName, String> {
    match value.split_once('.') {
        Some((component, slot)) if !component.is_empty() && !slot.is_empty() => Ok(SlotName {
            component: component.to_string(),
            slot: slot.to_string(),
        }),
        _ => Err("write COMPONENT.SLOT, such as claude-home.agents".to_string()),
    }
}

fn parse_local_file(value: &str) -> std::result::Result<LocalFile, String> {
    let (slot, path) = value
        .split_once('=')
        .ok_or("write COMPONENT.SLOT=PATH, such as claude-home.agents=~/AGENTS.md")?;
    Ok(LocalFile {
        slot: parse_slot(slot)?,
        path: path.to_string(),
    })
}

/// The options of `set add`.
#[derive(Debug, Args)]
pub struct AddArgs {
    /// The prefix of the set: its items are named `<prefix>/<name>`.
    #[arg(value_name = "PREFIX")]
    prefix: String,
    /// The address of the repository: `https://` or SSH, without a login.
    #[arg(long, value_name = "URL")]
    url: String,
    /// The path of the set file in the repository.
    #[arg(long, value_name = "PATH")]
    file: String,
    /// The branch, tag or commit to track. Default: the default branch.
    #[arg(long = "ref", value_name = "REF")]
    git_ref: Option<String>,
    /// The name of a task secret that the repositories of the set may use.
    /// May be given more than once.
    #[arg(long = "credential", value_name = "NAME")]
    credentials: Vec<String>,
    /// The file or directory of this computer for a slot of a component of
    /// the set. May be given more than once.
    #[arg(
        long = "local-file",
        value_name = "COMPONENT.SLOT=PATH",
        value_parser = parse_local_file
    )]
    local_files: Vec<LocalFile>,
}

/// The options of `set edit`.
#[derive(Debug, Args)]
pub struct EditArgs {
    /// The prefix of the registered set. It cannot be changed.
    #[arg(value_name = "PREFIX")]
    prefix: String,
    /// A new address of the repository.
    #[arg(long, value_name = "URL")]
    url: Option<String>,
    /// A new path of the set file.
    #[arg(long, value_name = "PATH")]
    file: Option<String>,
    /// A new branch, tag or commit to track.
    #[arg(long = "ref", value_name = "REF", conflicts_with = "no_ref")]
    git_ref: Option<String>,
    /// Track the default branch.
    #[arg(long)]
    no_ref: bool,
    /// Adds the name of a task secret. May be given more than once.
    #[arg(long = "credential", value_name = "NAME")]
    credentials: Vec<String>,
    /// Removes the name of a task secret. May be given more than once.
    #[arg(long = "no-credential", value_name = "NAME")]
    no_credentials: Vec<String>,
    /// Sets the local path of a slot. May be given more than once.
    #[arg(
        long = "local-file",
        value_name = "COMPONENT.SLOT=PATH",
        value_parser = parse_local_file
    )]
    local_files: Vec<LocalFile>,
    /// Clears the local path of a slot. May be given more than once.
    #[arg(
        long = "no-local-file",
        value_name = "COMPONENT.SLOT",
        value_parser = parse_slot
    )]
    no_local_files: Vec<SlotName>,
}

/// The options of `set show`.
#[derive(Debug, Args)]
pub struct ShowArgs {
    /// The prefix of the registered set.
    #[arg(value_name = "PREFIX")]
    prefix: String,
    /// Prints JSON instead of text.
    #[arg(long)]
    json: bool,
}

/// Runs `command` with `client`. `secrets` tells which secrets have a value;
/// `None`: that is not known.
pub async fn operate(
    client: &CatalogueClient,
    secrets: Option<&dyn SecretApi>,
    command: SetCommand,
    terminal: &dyn Terminal,
) -> Result<()> {
    let run = Run {
        client,
        secrets,
        terminal,
    };
    match command {
        SetCommand::Add(args) => run.add(args).await,
        SetCommand::Edit(args) => run.edit(args).await,
        SetCommand::Show(args) => run.show(args).await,
    }
}

struct Run<'a> {
    client: &'a CatalogueClient,
    secrets: Option<&'a dyn SecretApi>,
    terminal: &'a dyn Terminal,
}

/// An error of the client as a failure of the command. A file that changed is
/// said in the words of this command.
fn set_error(error: Error) -> CliError {
    match error {
        Error::Changed => CliError::failure(
            "catalog-sets.yaml changed while this command ran, so nothing was written: run it \
             again",
        ),
        error => cli_error(error),
    }
}

/// The problem of an option, in the form of the client: `field: reason`.
fn refused(field: &str, reason: &str) -> CliError {
    CliError::failure(format!("{field}: {reason}"))
}

impl Run<'_> {
    fn show_text(&self, text: impl AsRef<str>) {
        self.terminal.show(text.as_ref());
    }

    async fn add(&self, args: AddArgs) -> Result<()> {
        let opened = self.client.open_set(None).await.map_err(set_error)?;
        let mut form = SetForm {
            prefix: args.prefix,
            url: args.url,
            git_ref: args.git_ref,
            file: args.file,
            credentials: Vec::new(),
            local_files: BTreeMap::new(),
        };
        for name in args.credentials {
            if !form.credentials.contains(&name) {
                form.credentials.push(name);
            }
        }
        for local in args.local_files {
            set_path(&mut form, local);
        }
        self.save(opened, form).await
    }

    async fn edit(&self, args: EditArgs) -> Result<()> {
        let opened = self
            .client
            .open_set(Some(&args.prefix))
            .await
            .map_err(set_error)?;
        let mut form = opened.form.clone();
        if let Some(url) = args.url {
            form.url = url;
        }
        if let Some(file) = args.file {
            form.file = file;
        }
        if args.no_ref {
            form.git_ref = None;
        } else if args.git_ref.is_some() {
            form.git_ref = args.git_ref;
        }
        for name in args.credentials {
            if !form.credentials.contains(&name) {
                form.credentials.push(name);
            }
        }
        for name in args.no_credentials {
            let Some(at) = form.credentials.iter().position(|known| *known == name) else {
                return Err(refused(
                    "credentials",
                    &format!("'{name}' is not in the set, so it cannot be removed"),
                ));
            };
            form.credentials.remove(at);
        }
        for local in args.local_files {
            set_path(&mut form, local);
        }
        for SlotName { component, slot } in args.no_local_files {
            let removed = form
                .local_files
                .get_mut(&component)
                .and_then(|slots| slots.remove(&slot));
            if removed.is_none() {
                return Err(refused(
                    &format!("local_files.{component}.{slot}"),
                    "no path is mapped, so there is nothing to remove",
                ));
            }
        }
        form.local_files.retain(|_, slots| !slots.is_empty());
        self.save(opened, form).await
    }

    /// Reads the set file when the consent allows it, then saves.
    async fn save(&self, opened: OpenedSet, form: SetForm) -> Result<()> {
        let OpenedSet { is_new, stamp, .. } = opened;
        let prompts = if self.terminal.is_interactive() {
            Prompts::Ask
        } else {
            Prompts::Never
        };
        let read = self
            .client
            .read_set(&form, is_new, prompts)
            .await
            .map_err(set_error)?;
        let preview = match read {
            SetRead::Read(preview) => Some(preview),
            SetRead::Waiting(waiting) => self.consent(&form, is_new, prompts, &waiting).await?,
        };
        let saved = match &preview {
            Some(_) => self.client.save_set(&form, is_new, &stamp).await,
            None => self.client.save_set_unread(&form, is_new, &stamp).await,
        }
        .map_err(set_error)?;
        let verb = if is_new { "Added" } else { "Saved" };
        self.show_text(format!("{verb} the set '{}'.\n", saved.prefix));
        for warning in &saved.warnings {
            self.show_text(format!("Warning: {warning}\n"));
        }
        match preview {
            Some(preview) => self.show_text(self.secrets_without_value(preview).await),
            None => self.show_text(format!(
                "The slots were not read: the fetch of '{}' waits for your consent. \
                 `narsor-cli catalog check` in a terminal asks for it. The approval refuses a \
                 slot that needs a file and has none.\n",
                form.url
            )),
        }
        self.show_text(
            "\nThe set is not approved yet: `narsor-cli catalog check` fetches it, and \
             `narsor-cli catalog approve --sets` approves it.\n",
        );
        Ok(())
    }

    /// Asks the consent of the owner for the fetch, as `catalog check` does,
    /// and reads again with it. `None`: no consent, so no read.
    async fn consent(
        &self,
        form: &SetForm,
        is_new: bool,
        prompts: Prompts,
        waiting: &Waiting,
    ) -> Result<Option<SetPreview>> {
        if !self.terminal.is_interactive() {
            return Ok(None);
        }
        self.show_text(text::consent(waiting));
        let question = format!("\n{} [y/N] ", text::consent_question(waiting));
        let answer = self
            .terminal
            .ask(&question)
            .await
            .map_err(|error: io::Error| {
                CliError::failure(format!("cannot read the answer: {error}"))
            })?;
        if !matches!(answer.trim().to_lowercase().as_str(), "y" | "yes") {
            return Ok(None);
        }
        self.client
            .agree_fetch(form, &waiting.id)
            .await
            .map_err(set_error)?;
        match self
            .client
            .read_set(form, is_new, prompts)
            .await
            .map_err(set_error)?
        {
            SetRead::Read(preview) => Ok(Some(preview)),
            SetRead::Waiting(_) => Ok(None),
        }
    }

    /// What the owner must still give: the secrets of the set that have no
    /// value. Empty text when all have one, or when that is not known.
    async fn secrets_without_value(&self, preview: SetPreview) -> String {
        let Some(secrets) = self.secrets else {
            return String::new();
        };
        let Ok(view) = secrets.control_secrets().await else {
            return String::new();
        };
        let mut out = String::new();
        for secret in preview.with_state(&view).secrets {
            if secret.has_value == Some(false) {
                let _ = writeln!(
                    out,
                    "\nNo value yet: {} ({}). Give it with `narsor-cli secret set {} --runtime \
                     {} < file`.",
                    secret.name,
                    secret.runtime.as_str(),
                    secret.name,
                    secret.runtime.as_str()
                );
            }
        }
        out
    }

    async fn show(&self, args: ShowArgs) -> Result<()> {
        let opened = self
            .client
            .open_set(Some(&args.prefix))
            .await
            .map_err(set_error)?;
        let form = opened.form;
        let (read, preview) = match self.client.read_set(&form, false, Prompts::Never).await {
            Ok(SetRead::Read(preview)) => (ReadState::Read, Some(preview)),
            Ok(SetRead::Waiting(_)) => (ReadState::WaitsForConsent, None),
            Err(error @ Error::Fields(_)) => return Err(set_error(error)),
            Err(error) => (ReadState::Failed(error.to_string()), None),
        };
        let preview = match (preview, self.secrets) {
            (Some(preview), Some(secrets)) => Some(match secrets.control_secrets().await {
                Ok(view) => preview.with_state(&view),
                Err(_) => preview,
            }),
            (preview, _) => preview,
        };
        let view = ShowView::of(&form, read, preview);
        if args.json {
            self.show_text(safe_json_output(&view)?);
        } else {
            self.show_text(view.text());
        }
        Ok(())
    }
}

/// Sets the path of a slot in the form.
fn set_path(form: &mut SetForm, local: LocalFile) {
    form.local_files
        .entry(local.slot.component)
        .or_default()
        .insert(local.slot.slot, local.path);
}

/// What became of the read of the set file.
enum ReadState {
    Read,
    WaitsForConsent,
    Failed(String),
}

/// `set show --json`.
#[derive(Debug, Serialize)]
struct ShowView {
    prefix: String,
    url: String,
    #[serde(rename = "ref")]
    git_ref: Option<String>,
    file: String,
    credentials: Vec<String>,
    read: ReadView,
    slots: Vec<SlotRow>,
    secrets: Vec<SecretRow>,
}

#[derive(Debug, Serialize)]
struct ReadView {
    /// `read`, `waits_for_consent` or `failed`.
    state: &'static str,
    problem: Option<String>,
}

#[derive(Debug, Serialize)]
struct SlotRow {
    component: String,
    slot: String,
    target: String,
    optional: bool,
    path: Option<String>,
    /// `mapped`, `unmapped_optional` or `missing`.
    state: &'static str,
}

#[derive(Debug, Serialize)]
struct SecretRow {
    name: String,
    runtime: SecretRuntime,
    items: Vec<String>,
    /// `None`: not known.
    has_value: Option<bool>,
}

impl ShowView {
    fn of(form: &SetForm, read: ReadState, preview: Option<SetPreview>) -> Self {
        let (state, problem) = match read {
            ReadState::Read => ("read", None),
            ReadState::WaitsForConsent => ("waits_for_consent", None),
            ReadState::Failed(problem) => ("failed", Some(problem)),
        };
        let (slots, secrets) = preview
            .map(|preview| (preview.slots, preview.secrets))
            .unwrap_or_default();
        Self {
            prefix: form.prefix.clone(),
            url: form.url.clone(),
            git_ref: form.git_ref.clone(),
            file: form.file.clone(),
            credentials: form.credentials.clone(),
            read: ReadView { state, problem },
            slots: slots
                .into_iter()
                .map(|slot| SlotRow {
                    component: slot.component.to_string(),
                    slot: slot.slot.to_string(),
                    target: slot.target.to_string(),
                    optional: slot.optional,
                    state: match (&slot.path, &slot.problem, slot.optional) {
                        (Some(_), None, _) => "mapped",
                        (None, _, true) => "unmapped_optional",
                        _ => "missing",
                    },
                    path: slot.path.map(|path| path.to_string()),
                })
                .collect(),
            secrets: secrets
                .into_iter()
                .map(|secret| SecretRow {
                    name: secret.name.to_string(),
                    runtime: secret.runtime,
                    items: secret.items.iter().map(ToString::to_string).collect(),
                    has_value: secret.has_value,
                })
                .collect(),
        }
    }

    fn text(&self) -> String {
        let mut out = format!("Set {}\n", self.prefix);
        let _ = writeln!(out, "  url:         {}", self.url);
        let _ = writeln!(
            out,
            "  ref:         {}",
            self.git_ref.as_deref().unwrap_or("(default branch)")
        );
        let _ = writeln!(out, "  file:        {}", self.file);
        if !self.credentials.is_empty() {
            let _ = writeln!(out, "  credentials: {}", self.credentials.join(", "));
        }
        match (self.read.state, &self.read.problem) {
            ("read", _) => {}
            ("waits_for_consent", _) => out.push_str(
                "\nThe set file was not read: the fetch waits for your consent. \
                 `narsor-cli catalog check` in a terminal asks for it.\n",
            ),
            (_, problem) => {
                let _ = writeln!(
                    out,
                    "\nThe set file could not be read: {}",
                    problem.as_deref().unwrap_or("unknown problem")
                );
            }
        }
        if !self.slots.is_empty() {
            out.push_str("\nSlots:\n");
            for slot in &self.slots {
                let path = slot.path.as_deref().unwrap_or("no file");
                let _ = writeln!(
                    out,
                    "  {} {} -> {}: {path} ({})",
                    slot.component,
                    slot.slot,
                    slot.target,
                    slot.state.replace('_', " ")
                );
            }
        }
        if !self.secrets.is_empty() {
            out.push_str("\nSecrets:\n");
            for secret in &self.secrets {
                let value = match secret.has_value {
                    Some(true) => "has a value",
                    Some(false) => "no value",
                    None => "value not known",
                };
                let _ = writeln!(
                    out,
                    "  {} ({}): {value}; used by {}",
                    secret.name,
                    secret.runtime.as_str(),
                    secret.items.join(", ")
                );
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_local_file_option_splits_at_the_first_dot_and_the_first_equals_sign() {
        let parsed = parse_local_file("claude-home.agents=~/a=b.md").unwrap();

        assert_eq!(parsed.slot.component, "claude-home");
        assert_eq!(parsed.slot.slot, "agents");
        assert_eq!(parsed.path, "~/a=b.md");
        assert!(parse_local_file("agents=~/a.md").is_err());
        assert!(parse_local_file("claude-home.agents").is_err());
    }
}
