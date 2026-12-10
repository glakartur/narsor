//! Commands on the remote-aware control plane (U8): `task`, `backend`,
//! `auth` and the operator half of `controller`.
//!
//! Every one of them talks to the control plane's owner API only
//! (`/control/v1`, `/auth/v1`): a task is named by its id, never by a
//! backend address, and the only credential sent is the caller's own token
//! (R1, R41). Where the control plane is comes from
//! [`crate::api::ServerTarget`]: `--server` / `NARSOR_SERVER` with an OIDC
//! token for a network deployment, otherwise the trusted local daemon of
//! the state directory, launched when none runs.
//!
//! The token is never a command-line value — argv is visible to every user
//! of the machine. It comes, in this order, from a file (`--token-file`,
//! `NARSOR_TOKEN_FILE`), a helper command (`--token-command`,
//! `NARSOR_TOKEN_COMMAND`), `NARSOR_TOKEN`, or the login store that
//! `auth login` writes (one `0600` file per server in
//! `~/.cache/narsor/login`, refreshed before it expires). Files, commands
//! and the login store are read again after a `401`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use clap::Subcommand;
use futures::StreamExt as _;
use serde_json::{Map, Value};

use super::task_text::{
    age, awaiting_input, command_outcome, conversation_lines, conversation_origin,
    default_backend_line, default_harness_line, detail_lines, event_line, list_line, next_waiting,
    record_unreadable_detail, refresh_outcome_lines, safe_json, status_badge, task_state_name,
    waiting_summary, PAGE_BYTE_BUDGET,
};
use crate::api::login::{self, FlowEnvironment};
use crate::api::{
    ApiClient, ClientError, ConversationResponse as PageResponse, HumanInputDeliveryDto,
    OidcClientConfig, ServerTarget, TokenSource, UsageSource,
};
use crate::chat_entry_text::chat_entry_lines;
use crate::conductor::{ChatEntry, ConductorView};
use crate::config::Flags;
use crate::controller_protocol::{
    ConductorReadQuery, ConductorReadResponse, ConversationPageQuery, CreateEnrollmentRequest,
    CreateTaskRequest, ExecutionEventsQuery, ExecutionEventsResponse, LaunchRequest,
    MoveTaskRequest, OwnerCommandRequest, SetDefaultBackendRequest, SubmitInputRequest,
    SubmitOperatorCommandRequest, TaskSummary, WorkspaceRequest, WORKSTATION_RISK,
};
use crate::domain::without_unsafe_chars;
use crate::materials::{snapshot_paths, write_files, MaterialLimits, WriteMode};
use narsor_protocol::api::MaterialOrigin;
use narsor_protocol::controller::{
    MoveTaskTarget, OperatorCommand, OperatorCommandStatus, OwnerCommand,
    RefreshEnvironmentRequest, TaskEvent, MAIN_THREAD_ID,
};
use narsor_protocol::harness::{display_name, CLAUDE_CODE};
use narsor_protocol::identifier::TaskId;

use super::commands::{conversation_entry_lines, permission_decision, CliError, Result};
use super::control_text::usage_lines;
use super::task_registry::{
    capabilities, create_from_file, repo, validate, workflows, RepoCommand,
};
use super::WorkflowCommand;

/// The environment variable holding a fixed token.
pub const TOKEN_ENV: &str = "NARSOR_TOKEN";

/// Workflow inspection uses the server's resolved catalogue through its owner API.
pub(super) async fn workflow(
    command: WorkflowCommand,
    target: &ServerTarget,
    state: &Path,
    flags: &Flags,
) -> Result<()> {
    let client = client(target, state, flags).await?;
    match command {
        WorkflowCommand::List => {
            let listing = client
                .control_workflows()
                .await
                .map_err(|error| failure("Could not load workflows", error))?;
            if listing.workflows.is_empty() {
                println!("No workflows are reachable.");
                return Ok(());
            }
            println!("{:<28} {:<10} DESCRIPTION", "NAME", "SOURCE");
            for workflow in listing.workflows {
                println!(
                    "{:<28} {:<10} {}",
                    workflow.name,
                    workflow.origin_label,
                    workflow.description.as_deref().unwrap_or("-")
                );
                if !workflow.shadow_labels.is_empty() {
                    println!(
                        "{:<28} {:<10} overrides: {}",
                        "",
                        "",
                        workflow.shadow_labels.join(", ")
                    );
                }
            }
            Ok(())
        }
        WorkflowCommand::Show { workflow } => {
            if Path::new(&workflow).is_file() {
                let content = std::fs::read_to_string(&workflow).map_err(|error| {
                    CliError::failure(format!("Could not read '{workflow}': {error}"))
                })?;
                print!("{content}");
                if !content.ends_with('\n') {
                    println!();
                }
                return Ok(());
            }
            let found = client
                .control_workflow_source(&workflow, false)
                .await
                .map_err(|error| {
                    failure(&format!("Could not resolve workflow '{workflow}'"), error)
                })?;
            eprintln!("Workflow '{}' — {}.", found.name, found.origin_label);
            print!("{}", found.content);
            if !found.content.ends_with('\n') {
                println!();
            }
            Ok(())
        }
        WorkflowCommand::Eject { name, to, force } => {
            let listing = client
                .control_workflows()
                .await
                .map_err(|error| failure("Could not load workflows", error))?;
            let canonical = name
                .strip_suffix(".yaml")
                .or_else(|| name.strip_suffix(".yml"))
                .unwrap_or(&name);
            if listing
                .workflows
                .iter()
                .any(|item| item.has_builtin.is_none())
            {
                return Err(CliError::failure(
                    "The connected narsor-server is too old for workflow eject; upgrade narsor-server and try again.",
                ));
            }
            let names = listing
                .workflows
                .iter()
                .filter(|item| item.has_builtin == Some(true))
                .map(|item| item.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            let found = listing
                .workflows
                .iter()
                .find(|item| item.name == canonical && item.has_builtin == Some(true));
            if found.is_none() {
                return Err(CliError::usage(format!(
                    "There is no built-in workflow named '{canonical}'. Available built-in workflows: {}.",
                    names
                )));
            }
            let directory = match to {
                Some(path) => path,
                None => crate::config::client_paths::user_workflows_dir().ok_or_else(|| {
                    CliError::usage("No user configuration directory; specify --to.")
                })?,
            };
            let content = client
                .control_workflow_source(canonical, true)
                .await
                .map_err(|error| {
                    failure(
                        &format!("Could not load built-in workflow '{canonical}'"),
                        error,
                    )
                })?;
            std::fs::create_dir_all(&directory).map_err(|error| {
                CliError::failure(format!(
                    "Could not create '{}': {error}",
                    directory.display()
                ))
            })?;
            let path = directory.join(format!("{canonical}.yaml"));
            if path.exists() && !force {
                return Err(CliError::failure(format!(
                    "'{}' already exists — pass --force to overwrite it.",
                    path.display()
                )));
            }
            std::fs::write(&path, content.content).map_err(|error| {
                CliError::failure(format!("Could not write '{}': {error}", path.display()))
            })?;
            println!("Wrote {}", path.display());
            let refreshed = client
                .control_workflows()
                .await
                .map_err(|error| failure("Could not check the workflow search order", error))?;
            if let Some(selected) = refreshed
                .workflows
                .iter()
                .find(|item| item.name == canonical)
            {
                if selected.source == narsor_protocol::controller::WorkflowSource::User {
                    println!("'{canonical}' now resolves to this copy instead of the built-in.");
                } else {
                    println!("Note: '{canonical}' still resolves to {} — that copy has precedence over this one.", selected.origin_label);
                }
            }
            Ok(())
        }
    }
}

/// `narsor task …` — remote tasks on any backend.
#[derive(Debug, Subcommand)]
pub enum TaskCommand {
    /// Creates a task and queues it on a backend: from a workflow of the
    /// catalogue, or — on a local daemon — from a workflow file (`--file`).
    Create {
        /// Workflow to run (its id in the control plane's catalogue).
        #[arg(
            value_name = "WORKFLOW",
            required_unless_present_any = ["file", "stdin"],
            conflicts_with = "file"
        )]
        workflow: Option<String>,
        /// A workflow definition on the local daemon's disk, instead of a
        /// catalogue workflow: validated first (every violation is listed),
        /// then queued on the local backend. Not accepted by any other
        /// server (see `capabilities`).
        #[arg(
            long,
            value_name = "PATH",
            conflicts_with_all = [
                "workflow_version", "backend", "profile", "harness"
            ]
        )]
        file: Option<PathBuf>,
        /// Workflow version; the server catalogue's when omitted.
        #[arg(long = "workflow-version", value_name = "N")]
        workflow_version: Option<u32>,
        /// Workflow input, `name=value` (repeatable). A value that reads as
        /// JSON is taken as that; with `--file` the declared type decides.
        #[arg(long = "input", value_name = "NAME=VALUE")]
        inputs: Vec<String>,
        /// Registered repository for a workspace the workflow leaves to be
        /// chosen, `WORKSPACE=ID` (repeatable). Every such workspace needs one.
        #[arg(long = "repository", value_name = "WORKSPACE=ID")]
        repositories: Vec<String>,
        /// Branch for a workspace the workflow leaves to be chosen,
        /// `WORKSPACE=BRANCH` (repeatable); its `base_branch`, then the
        /// repository's default branch, when omitted.
        #[arg(long = "branch", value_name = "WORKSPACE=BRANCH")]
        branches: Vec<String>,
        /// Full commit id to clone for a Git workspace, `WORKSPACE=SHA`
        /// (repeatable).
        #[arg(long = "commit", value_name = "WORKSPACE=SHA")]
        commits: Vec<String>,
        /// Backend to pin the task to; the default backend when omitted.
        #[arg(long, value_name = "BACKEND")]
        backend: Option<String>,
        /// Environment profile; the owner default when omitted.
        #[arg(long, value_name = "PROFILE")]
        profile: Option<String>,
        /// Harness for agent steps that name none.
        #[arg(long, value_name = "HARNESS")]
        harness: Option<String>,
        /// Client-chosen task id: repeating the same request with it is
        /// safe and returns the same task.
        #[arg(long = "task-id", value_name = "ID")]
        task_id: Option<String>,
        /// The task's ticket (`{{ task.ticket }}` in the workflow).
        #[arg(long, value_name = "TICKET")]
        ticket: Option<String>,
        /// The task's title (`{{ task.title }}`).
        #[arg(long, value_name = "TITLE")]
        title: Option<String>,
        /// Read the parameters as one JSON object on stdin, shaped as the
        /// options: `{"workflow", "workflow_version", "inputs": {NAME:
        /// VALUE}, "workspaces": {NAME: {"repository", "branch",
        /// "commit"}}, "ticket", "title", "backend", "profile", "harness",
        /// "task_id"}`. WORKFLOW and the options given as well override it:
        /// a value replaces the object's, an input or a workspace choice
        /// replaces the object's of the same name.
        #[arg(long, conflicts_with = "file")]
        stdin: bool,
    },
    /// In an observer's script only (`NARSOR_OBSERVER_RUN` set): answers
    /// the gate of the queue entry the run was started for, as a person
    /// answers it. Give `--choice` with its options, or `--data`. The first
    /// answer of an episode wins; a refused answer exits 1.
    Decide {
        /// The task waiting at the gate: the entry's `task_id`.
        #[arg(value_name = "TASK_ID")]
        task_id: String,
        /// The wait episode: the entry's `episode`.
        #[arg(long, value_name = "EPISODE")]
        episode: String,
        /// The choice, by its name.
        #[arg(long, value_name = "CHOICE")]
        choice: Option<String>,
        /// Why the script chose it; the task's history shows it.
        #[arg(long, value_name = "TEXT")]
        reason: Option<String>,
        /// A variable of the gate, `name=value` (repeatable); the value is
        /// text.
        #[arg(long = "var", value_name = "NAME=VALUE")]
        vars: Vec<String>,
        /// A variable of the gate whose value is the text of a file,
        /// `name=path` (repeatable).
        #[arg(long = "var-file", value_name = "NAME=PATH")]
        var_files: Vec<String>,
        /// Read the answer as one JSON object on stdin, `{"choice",
        /// "reason", "variables": {NAME: VALUE}}`. `--choice`, `--reason`,
        /// `--var` and `--var-file` given as well override it.
        #[arg(long)]
        stdin: bool,
    },
    /// Lists your tasks with backend, runner state and queue state, the
    /// attention mark (`?` asks, `!` is wrong) and the title.
    List {
        /// Only the archived tasks, newest archive first (the TUI's history).
        #[arg(long)]
        archived: bool,
        /// Print the tasks as JSON (an array of task summaries).
        #[arg(long)]
        json: bool,
    },
    /// Shows one task: title and links, what it waits on, observations with
    /// their age, inputs, timeline and conversation availability.
    Show {
        /// The task id.
        #[arg(value_name = "TASK_ID")]
        task_id: String,
        /// Print the task summary as JSON instead.
        #[arg(long)]
        json: bool,
        /// With `--json`, also compare the task's environment with the
        /// catalogue (`environment_drift`); the server reads the catalogue
        /// for it. The human-readable view always shows it.
        #[arg(long, requires = "json")]
        drift: bool,
    },
    /// Brings a running task to a safe point and releases its compute.
    Pause(CommandArgs),
    /// Continues a paused, interrupted or unknown task on its storage.
    Resume(CommandArgs),
    /// Starts an interrupted or unknown task afresh.
    Start(CommandArgs),
    /// Deletes the task's workload and storage. Cannot be undone.
    Archive(CommandArgs),
    /// Moves a queued task within its backend's queue.
    #[command(group(clap::ArgGroup::new("target").required(true).multiple(false)))]
    Move {
        /// The task id.
        #[arg(value_name = "TASK_ID")]
        task_id: String,
        /// Put it directly before this task.
        #[arg(long, value_name = "TASK_ID", group = "target")]
        before: Option<String>,
        /// Put it directly after this task.
        #[arg(long, value_name = "TASK_ID", group = "target")]
        after: Option<String>,
        /// Put it first.
        #[arg(long, group = "target")]
        top: bool,
        /// Put it last.
        #[arg(long, group = "target")]
        bottom: bool,
    },
    /// Re-resolves a stopped task's environment (task image, secrets, tools,
    /// profile) from the current catalogue; the workflow stays as it is.
    /// Refused while the task has a live workload: pause it first.
    RefreshEnv {
        /// The task id.
        #[arg(value_name = "TASK_ID")]
        task_id: String,
    },
    /// Cuts short the step the task's runner is working on; the execution
    /// is left recoverable (see `restart-step`).
    Interrupt(OperatorCommandArgs),
    /// Takes a manual transition out of the task's current state, to a
    /// state one of its declared transitions leads to — or, with
    /// `--override`, to any state its workflow has.
    Transition {
        #[command(flatten)]
        args: OperatorCommandArgs,
        /// The state to go to.
        #[arg(value_name = "TARGET")]
        target: String,
        /// Override the declared transitions. Needs a `--reason`, which is
        /// recorded in the task's audit trail, and a workflow that allows it:
        /// one in the unified state shape always does, one in the legacy
        /// shape only from a state with `allow_manual_override`.
        #[arg(long = "override")]
        forced: bool,
        /// Why the transition is overridden.
        #[arg(long, value_name = "TEXT")]
        reason: Option<String>,
    },
    /// Chooses the step a stopped task goes on from, with an optional
    /// comment for the agent.
    SelectStep {
        #[command(flatten)]
        args: OperatorCommandArgs,
        /// The step to go on from.
        #[arg(value_name = "STEP")]
        target: String,
        /// A comment for the agent. It goes to the end of the prompt of the
        /// first agent attempt of the chosen step and does not stay for
        /// later runs.
        #[arg(long, value_name = "TEXT")]
        note: Option<String>,
    },
    /// Starts the task's failed or interrupted step again, with a note for
    /// the agent's next attempt.
    RestartStep {
        #[command(flatten)]
        args: OperatorCommandArgs,
        /// An instruction for the agent's next attempt.
        #[arg(long, value_name = "TEXT")]
        note: Option<String>,
        /// Only restart the step failure with this key; refused when the
        /// task has moved on from it.
        #[arg(long = "failure-key", value_name = "KEY")]
        failure_key: Option<String>,
    },
    /// Answers the input request the task's runner waits on.
    Input {
        /// The task id.
        #[arg(value_name = "TASK_ID")]
        task_id: String,
        /// Form field value, `name=value` (repeatable). A value that reads
        /// as a JSON object or array is taken as that; anything else is text.
        #[arg(long = "field", value_name = "NAME=VALUE")]
        fields: Vec<String>,
        /// An artifact of the step's result, `name=path`, when resolving a
        /// problem (repeatable).
        #[arg(long = "artifact", value_name = "NAME=PATH")]
        artifacts: Vec<String>,
        /// A context variable of the step's result, `name=value`, when
        /// resolving a problem (repeatable). A value that reads as JSON
        /// (`3`, `true`, `["a"]`) is taken as that; anything else is text.
        #[arg(long = "variable", value_name = "NAME=VALUE")]
        variables: Vec<String>,
        /// Output label chosen explicitly.
        #[arg(long, value_name = "LABEL")]
        label: Option<String>,
        /// A remark kept with the answer; with `--permission`, a message
        /// the agent reads along with the decision.
        #[arg(long, value_name = "TEXT")]
        comment: Option<String>,
        /// Resolve a Claude permission wait: deny, allow-exact, allow-group,
        /// or allow-pattern with `--pattern`.
        #[arg(long = "permission", value_name = "DECISION", value_parser = ["deny", "allow-exact", "allow-group", "allow-pattern"])]
        permission: Option<String>,
        /// Which denial in the request to resolve; every denial when omitted.
        #[arg(long = "denial-index")]
        denial_index: Option<usize>,
        /// With `--permission allow-pattern`: the Bash command or its
        /// beginning followed by `*` to allow for the rest of the task; `*`
        /// allows every Bash command.
        #[arg(long = "pattern", value_name = "TEXT")]
        pattern: Option<String>,
        /// The wait to answer (its id as `show` lists it): refused when the
        /// task waits on something else.
        #[arg(long = "waiting-id", value_name = "ID")]
        waiting_id: Option<String>,
    },
    /// Prints the conversation summary, or one attempt's entries read from
    /// the live runner through the control plane.
    Conversation {
        /// The task id.
        #[arg(value_name = "TASK_ID")]
        task_id: String,
        /// The attempt to read; only the summary when omitted.
        #[arg(value_name = "ATTEMPT_ID")]
        attempt_id: Option<String>,
        /// First entry to read.
        #[arg(long, default_value_t = 0)]
        from: u64,
    },
    /// Prints the task's step timeline, one entry per attempt, marking the
    /// one under way.
    Steps {
        /// The task id.
        #[arg(value_name = "TASK_ID")]
        task_id: String,
    },
    /// Prints every value the task's workflow sees now: its context, the
    /// local values of each step and the conductor's state, one
    /// `path: value` row per line. Read through the task's runner, or a
    /// read-only runner started for a stopped task.
    State {
        /// The task id.
        #[arg(value_name = "TASK_ID")]
        task_id: String,
        /// The state as JSON, unflattened.
        #[arg(long)]
        json: bool,
    },
    /// Prints the task's control-plane events, or with `--execution` the
    /// raw events of its workflow execution (read from the live runner, or
    /// from the task's storage when this host holds it).
    Events {
        /// The task id.
        #[arg(value_name = "TASK_ID")]
        task_id: String,
        /// Keeps following new events (reconnecting as needed).
        #[arg(long, conflicts_with = "execution")]
        follow: bool,
        /// The execution's own events instead of the control plane's.
        #[arg(long)]
        execution: bool,
    },
    /// Follows the events of every task, from now or from `--cursor`.
    Watch {
        /// Resume after this stream cursor.
        #[arg(long, value_name = "CURSOR")]
        cursor: Option<String>,
    },
    /// The task's conductor: chat with it, read its history, confirm or
    /// reject its proposals, undo a decision, choose its harness.
    Conductor {
        /// What to do.
        #[command(subcommand)]
        action: ConductorCommand,
    },
    /// Bounded one-off files for a task: upload, list, download, delete.
    Materials {
        /// What to do.
        #[command(subcommand)]
        action: MaterialsCommand,
    },
    /// The control plane's registry of repositories: list, add, remove.
    Repo {
        /// What to do.
        #[command(subcommand)]
        action: RepoCommand,
    },
    /// Lists the workflows a task can be created from, with their source,
    /// description and inputs.
    Workflows,
    /// Checks a workflow file on the local daemon's disk and lists every
    /// violation. Fails when there is one.
    Validate {
        /// The workflow definition.
        #[arg(value_name = "PATH")]
        path: PathBuf,
    },
    /// Shows what the control plane offers: workflow paths, old executions,
    /// local repository paths.
    Capabilities,
}

/// `narsor task materials …` (U9).
#[derive(Debug, Subcommand)]
pub enum MaterialsCommand {
    /// Uploads a one-off snapshot of files and folders to the task. Each
    /// file goes in under its own name, each folder's content under the
    /// folder's name. Links are never followed; links and special files
    /// inside a folder are skipped and listed.
    Upload {
        /// The task id.
        #[arg(value_name = "TASK_ID")]
        task_id: String,
        /// Files and folders to send.
        #[arg(value_name = "PATH", required = true)]
        paths: Vec<PathBuf>,
        /// Material id: repeating the same upload with it is safe.
        #[arg(long = "id", value_name = "ID")]
        material_id: Option<String>,
        /// A label for people; the single path's name when omitted.
        #[arg(long, value_name = "TEXT")]
        label: Option<String>,
        /// Time to live in seconds; bounded by the control plane.
        #[arg(long = "ttl-secs", value_name = "SECONDS")]
        ttl_secs: Option<u64>,
    },
    /// Lists the task's materials, with delivery state and expiry.
    List {
        /// The task id.
        #[arg(value_name = "TASK_ID")]
        task_id: String,
    },
    /// Shows one material's files.
    Show {
        /// The task id.
        #[arg(value_name = "TASK_ID")]
        task_id: String,
        /// The material id.
        #[arg(value_name = "MATERIAL_ID")]
        material_id: String,
    },
    /// Downloads a material into a folder. Writes only inside it, never
    /// through a link, and refuses to overwrite an existing file unless
    /// `--force`.
    Download {
        /// The task id.
        #[arg(value_name = "TASK_ID")]
        task_id: String,
        /// The material id.
        #[arg(value_name = "MATERIAL_ID")]
        material_id: String,
        /// The folder to write into; created when missing.
        #[arg(value_name = "DEST_DIR")]
        dest: PathBuf,
        /// Replace existing regular files.
        #[arg(long)]
        force: bool,
    },
    /// Deletes a material at the control plane. A copy already delivered
    /// to the task's storage stays there until the task is archived.
    Delete {
        /// The task id.
        #[arg(value_name = "TASK_ID")]
        task_id: String,
        /// The material id.
        #[arg(value_name = "MATERIAL_ID")]
        material_id: String,
    },
}

/// Arguments of a runner state command.
#[derive(Debug, clap::Args)]
pub struct CommandArgs {
    /// The task id.
    #[arg(value_name = "TASK_ID")]
    pub task_id: String,
    /// Refuse unless the task is still at this generation.
    #[arg(long = "expected-generation", value_name = "N")]
    pub expected_generation: Option<u64>,
    /// Idempotency key; reuse it to retry safely. Generated when omitted.
    #[arg(long = "idempotency-key", value_name = "KEY")]
    pub idempotency_key: Option<String>,
}

/// `narsor task conductor …`.
#[derive(Debug, Subcommand)]
pub enum ConductorCommand {
    /// Writes a message to the conductor. Its answer arrives in the chat
    /// (see `history`).
    Chat {
        #[command(flatten)]
        args: OperatorCommandArgs,
        /// The chat thread to write in (see `threads`); the main thread
        /// when omitted.
        #[arg(long, value_name = "THREAD_ID")]
        thread: Option<String>,
        /// Start a new chat thread with this message, which gives the
        /// thread its title. The thread gets the id `--thread` names, or a
        /// new one the command prints; name it to retry with the same
        /// `--idempotency-key`.
        #[arg(long = "new-thread")]
        new_thread: bool,
        /// What to say.
        #[arg(value_name = "TEXT")]
        text: String,
    },
    /// Prints the conductor's state: what it works on, its diagnosis of a
    /// failed step, its proposals and decisions, and the chat of one
    /// thread.
    History {
        /// The task id.
        #[arg(value_name = "TASK_ID")]
        task_id: String,
        /// Only the chat entries after this sequence number.
        #[arg(long, default_value_t = 0)]
        after: u64,
        /// The chat thread to read (see `threads`); the main thread when
        /// omitted.
        #[arg(long, value_name = "THREAD_ID")]
        thread: Option<String>,
    },
    /// Lists the conductor's chat threads: id, last activity and title;
    /// the main thread first, then the one written in last.
    Threads {
        /// The task id.
        #[arg(value_name = "TASK_ID")]
        task_id: String,
    },
    /// Carries out a proposal of the conductor's.
    Confirm {
        #[command(flatten)]
        args: OperatorCommandArgs,
        /// The proposal's id (see `history`).
        #[arg(value_name = "PROPOSAL_ID")]
        proposal_id: String,
    },
    /// Turns a proposal of the conductor's down.
    Reject {
        #[command(flatten)]
        args: OperatorCommandArgs,
        /// The proposal's id (see `history`).
        #[arg(value_name = "PROPOSAL_ID")]
        proposal_id: String,
    },
    /// Takes back a chosen output of the conductor's (only the latest one).
    Undo {
        #[command(flatten)]
        args: OperatorCommandArgs,
        /// The decision's id (see `history`).
        #[arg(value_name = "DECISION_ID")]
        decision_id: String,
    },
}

/// Arguments shared by the commands that act on a task's runner.
#[derive(Debug, clap::Args)]
pub struct OperatorCommandArgs {
    /// The task id.
    #[arg(value_name = "TASK_ID")]
    pub task_id: String,
    /// Refuse unless the task is still at this generation.
    #[arg(long = "expected-generation", value_name = "N")]
    pub expected_generation: Option<u64>,
    /// Idempotency key; reuse it to retry safely. Generated when omitted.
    #[arg(long = "idempotency-key", value_name = "KEY")]
    pub idempotency_key: Option<String>,
    /// How long to wait for the runner to carry the command out before
    /// leaving it queued.
    #[arg(long = "wait-secs", value_name = "SECONDS", default_value_t = 30)]
    pub wait_secs: u64,
}

/// `narsor backend …`.
#[derive(Debug, Subcommand)]
pub enum BackendCommand {
    /// Shows or changes the default backend of new tasks.
    Default {
        /// What to do; `get` when omitted.
        #[command(subcommand)]
        action: Option<DefaultBackendAction>,
    },
}

/// `narsor backend default …`.
#[derive(Debug, Subcommand)]
pub enum DefaultBackendAction {
    /// Prints the effective default, the configured fallback and the
    /// override.
    Get,
    /// Makes `BACKEND` the default of tasks created from now on.
    Set {
        /// A registered backend id.
        #[arg(value_name = "BACKEND")]
        backend: String,
    },
    /// Removes the override: the configured default applies again.
    Reset,
}

/// `narsor harness …`.
#[derive(Debug, Subcommand)]
pub enum HarnessCommand {
    /// Shows or changes the default agent harness of the daemon.
    Default {
        /// What to do; `get` when omitted.
        #[command(subcommand)]
        action: Option<DefaultHarnessAction>,
        /// Print the selection as JSON instead (`effective`, `configured`,
        /// `override`, `supported`, `revision`).
        #[arg(long, global = true)]
        json: bool,
    },
}

/// `narsor harness default …`.
#[derive(Debug, Subcommand)]
pub enum DefaultHarnessAction {
    /// Prints the effective default, the configured fallback, the override
    /// and the harnesses this daemon supports.
    Get,
    /// Makes `HARNESS` the default of agent steps from now on.
    Set {
        /// A harness the daemon supports (see `get`).
        #[arg(value_name = "HARNESS")]
        harness: String,
    },
    /// Removes the override: the configured harness applies again.
    Reset,
}

/// `narsor auth …`.
#[derive(Debug, Subcommand)]
pub enum AuthCommand {
    /// Claims an unowned network-mode installation with its one-time code.
    Claim {
        /// The claim code the daemon printed at startup.
        #[arg(value_name = "CODE")]
        code: String,
    },
    /// Shows who the control plane takes you for.
    Whoami,
    /// Signs in with the identity provider of the instance and stores a
    /// refreshable token for this server (`~/.cache/narsor/login`).
    Login {
        /// The OIDC issuer, instead of the one the instance publishes.
        #[arg(long)]
        issuer: Option<String>,
        /// The public OIDC client id, instead of the published one.
        #[arg(long = "client-id")]
        client_id: Option<String>,
        /// A scope to ask for; repeat it. Replaces the published scopes.
        #[arg(long = "scope", value_name = "SCOPE")]
        scopes: Vec<String>,
        /// An extra authorization parameter; repeat it. Merged by key over
        /// the published ones.
        #[arg(long = "extra-param", value_name = "KEY=VALUE")]
        extra_params: Vec<String>,
        /// The loopback redirect URI (`http://127.0.0.1:8400/callback`).
        #[arg(long = "redirect-uri")]
        redirect_uri: Option<String>,
        /// Sign in with a device code instead of a browser on this computer.
        #[arg(long)]
        device: bool,
        /// Print the sign-in URL only; do not open a browser.
        #[arg(long = "no-browser")]
        no_browser: bool,
    },
    /// Revokes and deletes the stored login of this server.
    Logout,
}

/// What `auth login` was given on the command line; each value replaces
/// the one the instance publishes.
#[derive(Debug, Clone)]
pub struct LoginOptions {
    pub issuer: Option<String>,
    pub client_id: Option<String>,
    pub scopes: Vec<String>,
    pub extra_params: Vec<String>,
    pub redirect_uri: Option<String>,
    pub device: bool,
    /// Where the CLI runs (SSH, display), for the choice of the flow.
    pub environment: FlowEnvironment,
}

impl Default for LoginOptions {
    fn default() -> Self {
        Self {
            issuer: None,
            client_id: None,
            scopes: Vec::new(),
            extra_params: Vec::new(),
            redirect_uri: None,
            device: false,
            environment: FlowEnvironment {
                ssh_session: false,
                display: true,
            },
        }
    }
}

/// Who `auth login` signed in, as the server sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginSummary {
    pub issuer: Option<String>,
    pub subject: Option<String>,
    pub owner: bool,
    pub claimed: bool,
}

/// `narsor-cli controller …` for the installation operator.
#[derive(Debug, Subcommand)]
pub enum ControllerAdminCommand {
    /// Creates a one-time code that enrolls one controller for `BACKEND`.
    EnrollCode {
        /// The backend the controller will be scoped to.
        #[arg(value_name = "BACKEND")]
        backend: String,
        /// Label for the controller.
        #[arg(long, value_name = "NAME")]
        name: Option<String>,
        /// How long the code may be redeemed, in seconds.
        #[arg(long = "ttl-secs", value_name = "SECONDS")]
        ttl_secs: Option<u64>,
        /// Accept that a controller of a `local` backend runs every task the
        /// server sends as the user of its computer, without a container.
        /// Required for a `local` backend on a `workstation`.
        #[arg(long)]
        accept_workstation_risk: bool,
    },
    /// Lists every controller identity, revoked ones included.
    List,
    /// Revokes a controller identity and fences its lease.
    Revoke {
        /// The controller id.
        #[arg(value_name = "CONTROLLER_ID")]
        controller_id: String,
    },
}

/// Builds the target from the command line and the environment.
///
/// `NARSOR_TOKEN` is read here only, never accepted as a flag.
pub fn server_target(
    server: Option<String>,
    token_file: Option<PathBuf>,
    token_command: Option<String>,
) -> ServerTarget {
    let token = match (token_file, token_command) {
        (Some(file), _) => Some(TokenSource::File(file)),
        (None, Some(command)) => Some(TokenSource::Command(command)),
        (None, None) => std::env::var(TOKEN_ENV)
            .ok()
            .filter(|token| !token.trim().is_empty())
            .map(|token| TokenSource::Static(token.trim().to_string())),
    };
    ServerTarget {
        server: server.filter(|server| !server.trim().is_empty()),
        token,
    }
}

async fn client(target: &ServerTarget, state: &Path, flags: &Flags) -> Result<ApiClient> {
    crate::api::connect(target, state, flags)
        .await
        .map(with_wake_notice)
        .map_err(CliError::failure)
}

/// How long a command waits for a sleeping instance to wake.
const WAKE_BUDGET: std::time::Duration = std::time::Duration::from_secs(180);

/// `client`, waiting for a sleeping instance the gateway wakes; the first
/// wait prints `Waking the instance…` on stderr.
pub(crate) fn with_wake_notice(client: ApiClient) -> ApiClient {
    let told = std::sync::atomic::AtomicBool::new(false);
    client.with_wake_retry(WAKE_BUDGET, move |_| {
        if !told.swap(true, std::sync::atomic::Ordering::Relaxed) {
            eprintln!("{}", narsor_protocol::internal::INSTANCE_WAKING_MESSAGE);
        }
    })
}

/// Runs the top-level repository commands through the configured control-plane API.
pub async fn repo_admin(
    command: crate::cli::RepoCommand,
    target: &ServerTarget,
    state: &Path,
    flags: &Flags,
) -> Result<()> {
    let command = match command {
        crate::cli::RepoCommand::List => RepoCommand::List,
        crate::cli::RepoCommand::Show { id } => RepoCommand::Show { id },
        crate::cli::RepoCommand::Add {
            id,
            remote,
            name,
            provider,
            default_branch,
            description,
        } => RepoCommand::Add {
            id,
            remote,
            name,
            provider,
            default_branch,
            description,
        },
        crate::cli::RepoCommand::Remove { id } => RepoCommand::Remove { id },
    };
    let client = client(target, state, flags).await?;
    repo(&client, command).await
}

/// A [`ClientError`] as the operator reads it.
pub(super) fn failure(what: &str, error: ClientError) -> CliError {
    let detail = match error {
        ClientError::NotFound => "not found".to_string(),
        ClientError::Unauthorized => {
            "the control plane rejected the token (expired or wrong audience?)".to_string()
        }
        ClientError::Request { code, message } | ClientError::Refused { code, message } => {
            format!("{message} ({code})")
        }
        other => other.to_string(),
    };
    CliError::failure(format!("{what}: {detail}"))
}

/// What `task create` prints about the task it queued.
pub(super) fn print_created(task: &TaskSummary) {
    println!("Created task: {}", task.task_id);
    println!("Backend: {}", task.backend_id);
    print_status(task);
}

/// The task's current generation, for a request that must not apply to a
/// task that moved on meanwhile.
async fn current_generation(client: &ApiClient, task_id: &str) -> Result<u64> {
    let task = client
        .control_task(task_id)
        .await
        .map_err(|error| failure(&format!("Could not load task '{task_id}'"), error))?;
    Ok(task.generation)
}

/// Refuses unless the control plane is a trusted local daemon: the only one
/// that reads workflow files of its own disk for its owner. Any other
/// server is refused with the reason it gives.
pub(super) async fn require_local_daemon(client: &ApiClient, what: &str) -> Result<()> {
    let capabilities = client
        .control_capabilities()
        .await
        .map_err(|error| failure("Could not read the server's capabilities", error))?;
    if capabilities.workflow_paths {
        return Ok(());
    }
    let reason = capabilities
        .workflow_paths_reason
        .as_deref()
        .map(|reason| format!(": {reason}"))
        .unwrap_or_default();
    Err(CliError::failure(format!(
        "{what} needs the local daemon; '{}' is not one{}",
        without_unsafe_chars(&capabilities.connection_name),
        without_unsafe_chars(&reason)
    )))
}

/// The answer of `task input` from its command-line pieces: the form's
/// fields, the step's `artifacts` and `variables`, the chosen label and a
/// remark.
fn input_delivery(
    fields: &[String],
    artifacts: &[String],
    variables: &[String],
    label: &Option<String>,
    comment: &Option<String>,
    permission_decision: Option<narsor_protocol::api::PermissionDecisionDto>,
) -> Result<HumanInputDeliveryDto> {
    Ok(HumanInputDeliveryDto {
        values: field_values(fields)?,
        artifacts: artifacts
            .iter()
            .map(|pair| {
                split_pair("artifact", pair)
                    .map(|(name, path)| (name.to_string(), path.to_string()))
            })
            .collect::<Result<_>>()?,
        variables: parse_pairs("variable", variables)?,
        chosen_label: label.clone(),
        comment: comment.clone(),
        permission_decision,
        ..HumanInputDeliveryDto::default()
    })
}

/// The `--field name=value` pairs of a form. A form takes text (that is what
/// the TUI sends too); a value that reads as a JSON object or array is the
/// exception and goes in as that.
fn field_values(fields: &[String]) -> Result<Map<String, Value>> {
    let mut values = Map::new();
    for pair in fields {
        let (name, raw) = split_pair("field", pair)?;
        let value = match serde_json::from_str::<Value>(raw) {
            Ok(structured @ (Value::Object(_) | Value::Array(_))) => structured,
            _ => Value::String(raw.to_string()),
        };
        values.insert(name.to_string(), value);
    }
    Ok(values)
}

/// `value` as pretty JSON, cleaned of what a terminal would act on.
fn json_output<T: serde::Serialize>(value: &T) -> Result<String> {
    safe_json(value).map_err(|error| CliError::failure(format!("Could not write JSON: {error}")))
}

/// Prints a page of a conversation record: number, time, kind and text, with
/// a hint for how to continue when the record is still open.
pub(super) fn print_conversation_entries(
    entries: &[crate::api::ConversationEntryDto],
    next_entry: u64,
    closed: bool,
) {
    for line in entries.iter().flat_map(conversation_entry_lines) {
        println!("{line}");
    }
    if !closed {
        println!("(continue with --from {next_entry})");
    }
}

// ---------------------------------------------------------------------------
// task
// ---------------------------------------------------------------------------

/// The parameters of `task create`: the JSON object of `--stdin`, with the
/// options over it.
#[derive(Debug, Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateParams {
    #[serde(default)]
    workflow: Option<String>,
    #[serde(default)]
    workflow_version: Option<u32>,
    #[serde(default)]
    inputs: Map<String, Value>,
    #[serde(default)]
    workspaces: BTreeMap<String, WorkspaceRequest>,
    #[serde(default)]
    ticket: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    backend: Option<String>,
    #[serde(default)]
    profile: Option<String>,
    #[serde(default)]
    harness: Option<String>,
    #[serde(default)]
    task_id: Option<String>,
}

impl CreateParams {
    /// The request, and the version the caller asked for: absent, it is
    /// `0` in the request until the catalogue's version is known.
    fn into_request(self) -> Result<(CreateTaskRequest, Option<u32>)> {
        let workflow = self.workflow.ok_or_else(|| {
            CliError::usage("task create needs WORKFLOW, or \"workflow\" in the --stdin object")
        })?;
        let request = CreateTaskRequest {
            task_id: self.task_id,
            backend_id: self.backend,
            launch: LaunchRequest {
                workflow_id: workflow,
                workflow_version: self.workflow_version.unwrap_or_default(),
                inputs: Value::Object(self.inputs),
                workspaces: self.workspaces,
                profile: self.profile,
                harness: self.harness,
                resources: None,
                ticket: self.ticket,
                title: self.title,
            },
        };
        Ok((request, self.workflow_version))
    }
}

/// `option` when given, else `base`.
fn given_or<T: Clone>(option: &Option<T>, base: Option<T>) -> Option<T> {
    option.clone().or(base)
}

/// The create request of `command`, with the version it asked for (see
/// [`CreateParams::into_request`]). `stdin` is what `--stdin` read. `None`
/// for any command but `create` of a catalogue workflow.
pub fn create_request(
    command: &TaskCommand,
    stdin: Option<&str>,
) -> Result<Option<(CreateTaskRequest, Option<u32>)>> {
    let TaskCommand::Create {
        workflow,
        file: None,
        workflow_version,
        inputs,
        repositories,
        branches,
        commits,
        backend,
        profile,
        harness,
        task_id,
        ticket,
        title,
        stdin: from_stdin,
    } = command
    else {
        return Ok(None);
    };
    let base = if *from_stdin {
        serde_json::from_str::<CreateParams>(stdin.unwrap_or_default()).map_err(|error| {
            CliError::usage(format!(
                "Invalid --stdin — expected a JSON object of the task create parameters: {error}"
            ))
        })?
    } else {
        CreateParams::default()
    };
    let mut workspaces = base.workspaces;
    for (name, choice) in parse_workspaces(repositories, branches, commits)? {
        let merged = workspaces.entry(name).or_default();
        merged.repository = choice.repository.or(merged.repository.take());
        merged.branch = choice.branch.or(merged.branch.take());
        merged.commit = choice.commit.or(merged.commit.take());
    }
    let mut merged_inputs = base.inputs;
    merged_inputs.extend(parse_pairs("input", inputs)?);
    let params = CreateParams {
        workflow: given_or(workflow, base.workflow),
        workflow_version: given_or(workflow_version, base.workflow_version),
        inputs: merged_inputs,
        workspaces,
        ticket: given_or(ticket, base.ticket),
        title: given_or(title, base.title),
        backend: given_or(backend, base.backend),
        profile: given_or(profile, base.profile),
        harness: given_or(harness, base.harness),
        task_id: given_or(task_id, base.task_id),
    };
    params.into_request().map(Some)
}

/// What `--stdin` of `task create` or `task decide` reads; `None` without
/// it.
fn read_stdin(command: &TaskCommand) -> Result<Option<String>> {
    let wanted = matches!(
        command,
        TaskCommand::Create { stdin: true, .. } | TaskCommand::Decide { stdin: true, .. }
    );
    if !wanted {
        return Ok(None);
    }
    let mut text = String::new();
    std::io::Read::read_to_string(&mut std::io::stdin(), &mut text)
        .map_err(|error| CliError::usage(format!("Cannot read --stdin: {error}")))?;
    Ok(Some(text))
}

pub async fn task(
    command: TaskCommand,
    target: &ServerTarget,
    observer_run: Option<&str>,
    state: &Path,
    flags: &Flags,
) -> Result<()> {
    let stdin = read_stdin(&command)?;
    // An observer's script: the effect routes of its run, nothing else.
    if let Some(call) =
        super::observer_effect::effect_call(&command, observer_run, stdin.as_deref())?
    {
        let run_id = observer_run.unwrap_or_default();
        let client = super::observer_effect::effect_client(target)?;
        print!(
            "{}",
            super::observer_effect::perform(&client, run_id, &call).await?
        );
        return Ok(());
    }
    // Parse everything local before connecting: a usage error never needs
    // the control plane.
    let create = create_request(&command, stdin.as_deref())?;
    let delivery = match &command {
        TaskCommand::Input {
            fields,
            artifacts,
            variables,
            label,
            comment,
            permission,
            denial_index,
            pattern,
            ..
        } => Some(input_delivery(
            fields,
            artifacts,
            variables,
            label,
            comment,
            permission_decision(
                permission.as_deref(),
                *denial_index,
                pattern.as_deref(),
                comment.as_deref(),
            )?,
        )?),
        _ => None,
    };
    let client = client(target, state, flags).await?;

    match command {
        // Answered by `effect_call` above, a run or a usage error.
        TaskCommand::Decide { .. } => Err(CliError::usage(format!(
            "narsor-cli task decide is for the script of an observer run only: {} is not set",
            super::observer_effect::OBSERVER_RUN_ENV
        ))),
        TaskCommand::Create {
            file: Some(file),
            inputs,
            repositories,
            branches,
            commits,
            task_id,
            ..
        } => {
            let workspaces = parse_workspaces(&repositories, &branches, &commits)?;
            create_from_file(&client, &file, &inputs, workspaces, task_id).await
        }
        TaskCommand::Create { .. } => {
            let (mut request, requested_version) = create.expect("built above");
            if requested_version.is_none() {
                let listing = client
                    .control_workflows()
                    .await
                    .map_err(|error| failure("Could not list workflows", error))?;
                request.launch.workflow_version = listing
                    .workflows
                    .iter()
                    .find(|workflow| workflow.name == request.launch.workflow_id)
                    .and_then(|workflow| workflow.version)
                    .ok_or_else(|| {
                        CliError::usage(format!(
                            "Workflow '{}' is not in the server catalogue; pass --workflow-version.",
                            request.launch.workflow_id
                        ))
                    })?;
            }
            let task = client
                .create_control_task(&request)
                .await
                .map_err(|error| failure("Could not create the task", error))?;
            print_created(&task);
            Ok(())
        }
        TaskCommand::List { archived, json } => {
            let listing = if archived {
                client.control_tasks_archived(true).await
            } else {
                client.control_tasks().await
            }
            .map_err(|error| failure("Could not list the tasks", error))?;
            if json {
                println!("{}", json_output(&listing.tasks)?);
                return Ok(());
            }
            if listing.tasks.is_empty() {
                println!(
                    "{}",
                    if archived {
                        "No archived tasks."
                    } else {
                        "No remote tasks."
                    }
                );
            }
            for task in &listing.tasks {
                println!("{}", list_line(task));
            }
            Ok(())
        }
        TaskCommand::Show {
            task_id,
            json,
            drift,
        } => {
            // The comparison with the catalogue makes the server read it, so
            // JSON asks for it only with `--drift`; the human-readable view
            // shows it and always asks.
            let task = if json && !drift {
                client.control_task(&task_id).await
            } else {
                client.control_task_with_drift(&task_id).await
            }
            .map_err(|error| failure(&format!("Could not load task '{task_id}'"), error))?;
            if json {
                println!("{}", json_output(&task)?);
                return Ok(());
            }
            let timeline = client.control_timeline(&task_id).await.ok();
            let conversation = client.control_conversation(&task_id).await.ok();
            for line in detail_lines(&task, timeline.as_ref(), conversation.as_ref()) {
                println!("{}", line.text);
            }
            if !task.attention.is_empty() {
                // The next task that waits on you, like the TUI's `Space`:
                // best effort, the details above stand without it.
                if let Ok(listing) = client.control_tasks().await {
                    if let Some(next) = next_waiting(&listing.tasks, &task_id) {
                        println!("Next       waiting: {}", next.task_id);
                    }
                }
            }
            Ok(())
        }
        TaskCommand::Pause(args) => owner_command(&client, OwnerCommand::Pause, args).await,
        TaskCommand::Resume(args) => owner_command(&client, OwnerCommand::Resume, args).await,
        TaskCommand::Start(args) => owner_command(&client, OwnerCommand::Start, args).await,
        TaskCommand::Archive(args) => owner_command(&client, OwnerCommand::Archive, args).await,
        TaskCommand::Move {
            task_id,
            before,
            after,
            top,
            bottom,
        } => {
            let target = move_target(before, after, top, bottom)?;
            let generation = current_generation(&client, &task_id).await?;
            let task = client
                .control_move_task(
                    &task_id,
                    &MoveTaskRequest {
                        target,
                        expected_generation: Some(generation),
                    },
                )
                .await
                .map_err(|error| failure("Task not moved", error))?;
            println!("{} moved in its backend's queue.", task.task_id);
            Ok(())
        }
        TaskCommand::RefreshEnv { task_id } => {
            let generation = current_generation(&client, &task_id).await?;
            let response = client
                .control_refresh_environment(
                    &task_id,
                    &RefreshEnvironmentRequest {
                        expected_generation: Some(generation),
                    },
                )
                .await
                .map_err(|error| failure("Environment not refreshed", error))?;
            for line in refresh_outcome_lines(&task_id, &response.outcome) {
                println!("{line}");
            }
            Ok(())
        }
        TaskCommand::Interrupt(args) => {
            operator_command(&client, OperatorCommand::Interrupt, args).await
        }
        TaskCommand::Transition {
            args,
            target,
            forced,
            reason,
        } => {
            let command = OperatorCommand::Transition {
                target,
                forced,
                reason,
            };
            operator_command(&client, command, args).await
        }
        TaskCommand::SelectStep { args, target, note } => {
            let command = OperatorCommand::SelectStep { target, note };
            operator_command(&client, command, args).await
        }
        TaskCommand::RestartStep {
            args,
            note,
            failure_key,
        } => {
            let command = OperatorCommand::RestartStep { note, failure_key };
            operator_command(&client, command, args).await
        }
        TaskCommand::Input {
            task_id,
            waiting_id,
            permission,
            ..
        } => {
            let task = client
                .control_task(&task_id)
                .await
                .map_err(|error| failure(&format!("Could not load task '{task_id}'"), error))?;
            let Some(pending) = awaiting_input(&task) else {
                return Err(CliError::failure(format!(
                    "Task '{task_id}' is not waiting for input (state: {}).",
                    task_state_name(task.state)
                )));
            };
            if let Some(wanted) = waiting_id.filter(|wanted| *wanted != pending.id) {
                return Err(CliError::failure(format!(
                    "Task '{task_id}' is not waiting for input '{}'; it waits on: {}.",
                    without_unsafe_chars(&wanted),
                    without_unsafe_chars(&waiting_summary(&task.attention))
                )));
            }
            let permission_wait = pending.form.get("continuation").and_then(Value::as_str)
                == Some("resolve_permission");
            if permission_wait && permission.is_none() {
                return Err(CliError::failure(
                    "This task needs a permission decision. Use --permission deny, allow-exact, allow-group, or allow-pattern.",
                ));
            }
            if !permission_wait && permission.is_some() {
                return Err(CliError::failure(format!(
                    "--permission can only answer a {} permission request.",
                    display_name(CLAUDE_CODE)
                )));
            }
            let mut delivery = delivery.expect("built above");
            delivery.episode = Some(pending.id.clone());
            let response = client
                .control_input(
                    &task_id,
                    &SubmitInputRequest {
                        pending_input_id: pending.id.clone(),
                        idempotency_key: uuid::Uuid::new_v4().to_string(),
                        delivery,
                    },
                )
                .await
                .map_err(|error| failure("The answer was not accepted", error))?;
            println!(
                "Answer {} queued for request {} ({:?}); the runner picks it up on its next poll.",
                response.input.input_id, response.input.pending_input_id, response.input.status
            );
            Ok(())
        }
        TaskCommand::Conversation {
            task_id,
            attempt_id,
            from,
        } => {
            let summary = client
                .control_conversation(&task_id)
                .await
                .map_err(|error| failure(&format!("Could not load task '{task_id}'"), error))?;
            let Some(attempt_id) = attempt_id else {
                let task = client
                    .control_task(&task_id)
                    .await
                    .map_err(|error| failure(&format!("Could not load task '{task_id}'"), error))?;
                for line in conversation_lines(
                    task.as_of,
                    &summary,
                    task.runner
                        .as_ref()
                        .and_then(|runner| runner.last_contact_at),
                ) {
                    println!("{}", line.text);
                }
                return Ok(());
            };
            let page = client
                .control_conversation_page(
                    &task_id,
                    &attempt_id,
                    &ConversationPageQuery {
                        from,
                        byte_budget: Some(PAGE_BYTE_BUDGET),
                    },
                )
                .await
                .map_err(|error| match record_unreadable_detail(&error) {
                    Some(detail) => CliError::failure(format!(
                        "The conversation record of task '{task_id}' could not be read: {detail}"
                    )),
                    None => failure("The conversation cannot be read", error),
                })?;
            match page {
                PageResponse::Recorded {
                    entries,
                    next_entry,
                    closed,
                    source,
                    recorded_at,
                    ..
                } => {
                    println!(
                        "{}",
                        conversation_origin(
                            chrono::Utc::now(),
                            source.unwrap_or_default(),
                            recorded_at
                        )
                    );
                    if entries.is_empty() {
                        println!("(no entries from here)");
                    }
                    print_conversation_entries(&entries, next_entry, closed);
                    Ok(())
                }
                PageResponse::NoRecord => Err(CliError::failure(format!(
                    "No conversation record for attempt '{attempt_id}' of task '{task_id}'."
                ))),
            }
        }
        TaskCommand::Steps { task_id } => {
            let response = client
                .control_timeline(&task_id)
                .await
                .map_err(|error| failure(&format!("Could not load task '{task_id}'"), error))?;
            let Some(timeline) = response.timeline.filter(|t| !t.positions.is_empty()) else {
                println!("No steps.");
                return Ok(());
            };
            if let Some(current) = &response.current_position {
                println!("Under way: {}", without_unsafe_chars(current));
            }
            for position in &timeline.positions {
                crate::cli::commands::print_position(position);
            }
            Ok(())
        }
        TaskCommand::State { task_id, json } => {
            let lines = crate::cli::commands::task_state_lines(
                &client,
                &task_id,
                crate::cli::commands::READER_WAIT,
                json,
            )
            .await?;
            for line in lines {
                println!("{line}");
            }
            Ok(())
        }
        TaskCommand::Events {
            task_id,
            execution: true,
            ..
        } => execution_events(&client, &task_id).await,
        TaskCommand::Events {
            task_id, follow, ..
        } => {
            let events = client
                .control_events(&task_id, 0)
                .await
                .map_err(|error| failure(&format!("Could not load task '{task_id}'"), error))?;
            for event in &events {
                print_event(event);
            }
            if follow {
                // The listing's cursor covers every task; the stream is
                // restricted to this one, from now on.
                let listing = client
                    .control_tasks()
                    .await
                    .map_err(|error| failure("Could not read the stream cursor", error))?;
                follow_events(&client, Some(listing.cursor), Some(task_id)).await?;
            }
            Ok(())
        }
        TaskCommand::Conductor { action } => conductor(&client, action).await,
        TaskCommand::Materials { action } => materials(&client, action).await,
        TaskCommand::Repo { action } => repo(&client, action).await,
        TaskCommand::Workflows => workflows(&client).await,
        TaskCommand::Validate { path } => validate(&client, &path).await,
        TaskCommand::Capabilities => capabilities(&client).await,
        TaskCommand::Watch { cursor } => {
            let cursor = match cursor {
                Some(cursor) => cursor,
                None => {
                    client
                        .control_tasks()
                        .await
                        .map_err(|error| failure("Could not read the stream cursor", error))?
                        .cursor
                }
            };
            follow_events(&client, Some(cursor), None).await
        }
    }
}

/// Sends one `narsor task conductor chat` message: to the thread `--thread`
/// names, to a new thread with `--new-thread` (with an id made here when
/// none is named), else to the main thread. A message to a thread first
/// reads the conductor's state: a runner older than chat threads lists none
/// and would write the message in the main thread, so it is refused. Prints
/// the id of a new thread.
async fn conductor_chat(
    client: &ApiClient,
    args: OperatorCommandArgs,
    thread: Option<String>,
    new_thread: bool,
    text: String,
) -> Result<()> {
    let thread_id = match thread {
        Some(id) => Some(id),
        None if new_thread => Some(uuid::Uuid::new_v4().to_string()),
        None => None,
    };
    if thread_id.is_some()
        && read_conductor_threads(client, &args.task_id)
            .await?
            .threads
            .is_empty()
    {
        return Err(CliError::failure(
            "The task's runner does not know chat threads; nothing was sent. \
             Send without --thread and --new-thread to write in the main chat.",
        ));
    }
    let created = thread_id.clone().filter(|_| new_thread);
    if let Some(id) = &created {
        // Said before the message is sent: when sending fails, a retry
        // under the same idempotency key needs this id (`--thread`).
        eprintln!("Starting thread {id}.");
    }
    let chat = OperatorCommand::ConductorChat {
        text,
        thread_id,
        new_thread,
    };
    operator_command(client, chat, args).await?;
    if let Some(id) = created {
        println!("New thread: {id}");
    }
    Ok(())
}

/// Runs one `narsor task conductor` command.
async fn conductor(client: &ApiClient, command: ConductorCommand) -> Result<()> {
    let (args, command) = match command {
        ConductorCommand::History {
            task_id,
            after,
            thread,
        } => return conductor_history(client, &task_id, after, thread).await,
        ConductorCommand::Threads { task_id } => return conductor_threads(client, &task_id).await,
        ConductorCommand::Chat {
            args,
            thread,
            new_thread,
            text,
        } => return conductor_chat(client, args, thread, new_thread, text).await,
        ConductorCommand::Confirm { args, proposal_id } => {
            (args, OperatorCommand::ConfirmProposal { proposal_id })
        }
        ConductorCommand::Reject { args, proposal_id } => {
            (args, OperatorCommand::RejectProposal { proposal_id })
        }
        ConductorCommand::Undo { args, decision_id } => {
            (args, OperatorCommand::UndoDecision { decision_id })
        }
    };
    operator_command(client, command, args).await
}

/// Prints the conductor's state, then its chat page by page. A task whose
/// runner is not running is answered with what its storage holds when this
/// host has it, and with the reason when it has not.
async fn conductor_history(
    client: &ApiClient,
    task_id: &str,
    after: u64,
    thread: Option<String>,
) -> Result<()> {
    let mut query = ConductorReadQuery {
        after,
        limit: None,
        thread,
    };
    let mut first = true;
    loop {
        let view = read_conductor(client, task_id, &query).await?;
        if first {
            // A runner older than chat threads ignores the thread and
            // answers with the main chat.
            if query.thread.is_some() && view.threads.is_empty() {
                return Err(CliError::failure(
                    "The task's runner does not know chat threads. \
                     Read without --thread to see the main chat.",
                ));
            }
            // An id the runner does not list reads as an empty chat; a typo
            // must not look like a thread with no messages.
            if let Some(thread) = query
                .thread
                .as_deref()
                .filter(|id| !view.threads.iter().any(|listed| listed.id == *id))
            {
                return Err(CliError::failure(format!(
                    "The task's conductor has no chat thread '{}'. \
                     See its threads with `narsor-cli task conductor threads {task_id}`.",
                    without_unsafe_chars(thread)
                )));
            }
            print_conductor_overview(&view);
            first = false;
        }
        for entry in &view.chat {
            print_chat_entry(entry);
        }
        match view.chat.last() {
            Some(last) if view.chat_has_more => query.after = last.sequence,
            _ => return Ok(()),
        }
    }
}

/// Prints the conductor's chat threads, one per line: id, last activity
/// and title.
async fn conductor_threads(client: &ApiClient, task_id: &str) -> Result<()> {
    let view = read_conductor_threads(client, task_id).await?;
    if view.threads.is_empty() {
        println!("No chat threads: the task's runner does not know them.");
    }
    for thread in &view.threads {
        let title = if thread.id == MAIN_THREAD_ID {
            "(main thread)"
        } else {
            &thread.title
        };
        println!(
            "{:<36}  {}  {title}",
            thread.id,
            thread
                .last_activity
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
        );
    }
    Ok(())
}

/// The conductor's state for its list of threads, with as little chat as
/// a read returns.
async fn read_conductor_threads(client: &ApiClient, task_id: &str) -> Result<ConductorView> {
    let query = ConductorReadQuery {
        after: 0,
        limit: Some(1),
        thread: None,
    };
    read_conductor(client, task_id, &query).await
}

/// One read of the conductor's state. A task whose state is not available
/// is a failure of the command.
async fn read_conductor(
    client: &ApiClient,
    task_id: &str,
    query: &ConductorReadQuery,
) -> Result<ConductorView> {
    let response = client
        .control_conductor(task_id, query)
        .await
        .map_err(|error| failure("The conductor's state cannot be read", error))?;
    match response {
        // What the runner or the conductor wrote is not trusted with the
        // terminal, whoever served it.
        ConductorReadResponse::Available { conductor, .. } => Ok(conductor.cleaned()),
        ConductorReadResponse::Unavailable { message, .. } => Err(CliError::failure(format!(
            "The conductor's state is not available: {}",
            without_unsafe_chars(&message)
        ))),
    }
}

fn print_conductor_overview(view: &ConductorView) {
    match (&view.harness, &view.unavailable_reason) {
        (Some(harness), _) if view.available => println!("Conductor: running on {harness}"),
        (_, Some(reason)) => println!("Conductor: not running ({reason})"),
        _ => println!("Conductor: not running"),
    }
    for work in &view.working {
        println!(
            "Working: {:?} ({:?}){}",
            work.purpose,
            work.trigger,
            if work.running { "" } else { ", queued" }
        );
    }
    if let Some(failure) = &view.failure {
        println!(
            "Failed step {}: {}",
            failure.state_id,
            failure.reason.replace('\n', " ")
        );
    }
    for proposal in &view.proposals {
        println!(
            "Proposal {}  [{:?}]  {}",
            proposal.proposal_id, proposal.state, proposal.text
        );
    }
    for decision in &view.decisions {
        let note = match (decision.undone, decision.undoable) {
            (true, _) => " (undone)",
            (false, true) => " (can be undone)",
            (false, false) => "",
        };
        println!(
            "Decision {}  {}  {}{note}",
            decision.decision_id, decision.kind, decision.text
        );
    }
}

fn print_chat_entry(entry: &ChatEntry) {
    for line in chat_entry_lines(entry) {
        println!("{line}");
    }
}

/// Prints every event of the task's execution, page by page. A task whose
/// runner is not running (and whose storage this host does not hold) is
/// answered with the reason, which is a failure of the command, not of the
/// server.
async fn execution_events(client: &ApiClient, task_id: &str) -> Result<()> {
    let mut query = ExecutionEventsQuery::default();
    loop {
        let response = client
            .control_execution_events(task_id, &query)
            .await
            .map_err(|error| failure("The execution's events cannot be read", error))?;
        match response {
            ExecutionEventsResponse::Available {
                events, has_more, ..
            } => {
                for event in &events {
                    crate::cli::commands::print_event(event);
                }
                match events.last() {
                    Some(last) if has_more => query.after = last.sequence,
                    _ => return Ok(()),
                }
            }
            ExecutionEventsResponse::Unavailable { message, .. } => {
                return Err(CliError::failure(format!(
                    "The execution's events are not available: {}",
                    without_unsafe_chars(&message)
                )));
            }
        }
    }
}

/// Runs one `narsor task materials` command.
async fn materials(client: &ApiClient, command: MaterialsCommand) -> Result<()> {
    match command {
        MaterialsCommand::Upload {
            task_id,
            paths,
            material_id,
            label,
            ttl_secs,
        } => {
            let limits = MaterialLimits::default();
            let snapshot = snapshot_paths(&paths, &limits)
                .map_err(|error| CliError::failure(format!("Nothing was uploaded: {error}")))?;
            for skipped in &snapshot.skipped {
                eprintln!("skipped {}: {}", skipped.path.display(), skipped.reason);
            }
            let mut bundle = snapshot.bundle;
            bundle.manifest.material_id = material_id;
            if label.is_some() {
                bundle.manifest.label = label;
            }
            bundle.manifest.ttl_secs = ttl_secs;
            let body = bundle
                .encode()
                .map_err(|error| CliError::failure(format!("Nothing was uploaded: {error}")))?;
            let response = client
                .upload_material(&task_id, body.into())
                .await
                .map_err(|error| failure("The material was not uploaded", error))?;
            let material = &response.material;
            println!(
                "{} material {}: {} file(s), {} bytes, expires {}.",
                if response.replayed {
                    "Already uploaded:"
                } else {
                    "Uploaded"
                },
                material.material_id,
                material.file_count,
                material.total_bytes,
                material.expires_at.to_rfc3339()
            );
            println!("The task's runner receives it on its next poll; nothing is committed.");
            Ok(())
        }
        MaterialsCommand::List { task_id } => {
            let listing = client
                .materials(&task_id)
                .await
                .map_err(|error| failure(&format!("Could not load task '{task_id}'"), error))?;
            if listing.materials.is_empty() {
                println!("No materials.");
            }
            for material in &listing.materials {
                let state = match (material.origin, material.delivered_at) {
                    (MaterialOrigin::Runner, _) => "from the task".to_string(),
                    (MaterialOrigin::Owner, Some(at)) => format!("delivered {}", at.to_rfc3339()),
                    (MaterialOrigin::Owner, None) => "waiting for the runner".to_string(),
                };
                println!(
                    "{:<40} {:>5} file(s) {:>10} bytes  {:<34} expires {}  {}",
                    material.material_id,
                    material.file_count,
                    material.total_bytes,
                    state,
                    material.expires_at.to_rfc3339(),
                    material.label.as_deref().unwrap_or("")
                );
            }
            Ok(())
        }
        MaterialsCommand::Show {
            task_id,
            material_id,
        } => {
            let view = client
                .material(&task_id, &material_id)
                .await
                .map_err(|error| {
                    failure(&format!("Could not load material '{material_id}'"), error)
                })?;
            for file in &view.files {
                println!("{:>10}  {}  {}", file.size, file.sha256, file.path);
            }
            Ok(())
        }
        MaterialsCommand::Download {
            task_id,
            material_id,
            dest,
            force,
        } => {
            let (view, blobs) = client
                .fetch_material(&task_id, &material_id)
                .await
                .map_err(|error| failure(&format!("Could not download '{material_id}'"), error))?;
            std::fs::create_dir_all(&dest).map_err(|error| {
                CliError::failure(format!("Cannot create '{}': {error}", dest.display()))
            })?;
            let mode = if force {
                WriteMode::Overwrite
            } else {
                WriteMode::Refuse
            };
            let written = write_files(&dest, &view.files, &blobs, mode)
                .map_err(|error| CliError::failure(format!("Nothing was written: {error}")))?;
            println!(
                "Wrote {} file(s) of material {} into {}.",
                written.len(),
                material_id,
                dest.display()
            );
            Ok(())
        }
        MaterialsCommand::Delete {
            task_id,
            material_id,
        } => {
            let removed = client
                .delete_material(&task_id, &material_id)
                .await
                .map_err(|error| failure(&format!("Could not delete '{material_id}'"), error))?;
            println!(
                "Deleted material {} at the control plane ({} file(s)).",
                removed.material_id, removed.file_count
            );
            Ok(())
        }
    }
}

async fn follow_events(
    client: &ApiClient,
    cursor: Option<String>,
    task_id: Option<String>,
) -> Result<()> {
    let mut stream = Box::pin(client.follow_control_events(cursor, task_id));
    while let Some(item) = stream.next().await {
        match item {
            Ok(envelope) => {
                print_event(&envelope.event);
                eprintln!("cursor {}", envelope.cursor);
            }
            Err(error @ (ClientError::Unavailable(_) | ClientError::Server(_))) => {
                eprintln!("(reconnecting: {error})");
            }
            Err(error) => return Err(failure("The event stream ended", error)),
        }
    }
    Ok(())
}

async fn owner_command(client: &ApiClient, command: OwnerCommand, args: CommandArgs) -> Result<()> {
    let request = OwnerCommandRequest {
        command,
        idempotency_key: args
            .idempotency_key
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
        expected_generation: args.expected_generation,
    };
    let result = client.control_command(&args.task_id, &request).await;
    let outcome = command_outcome(command, &result);
    match result {
        Ok(response) => {
            println!("{}", outcome.text);
            print_status(&response.task);
            Ok(())
        }
        Err(ClientError::NotFound) => Err(CliError::failure(format!(
            "Task '{}' not found.",
            args.task_id
        ))),
        // A full backend (the outcome's warning) is reported like any other
        // refusal: nothing changed, the exit code says so.
        Err(_) => Err(CliError::failure(outcome.text)),
    }
}

/// How often a command waiting for its runner looks at the task again.
const COMMAND_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(250);

/// Sends an operator command to the task's runner and waits up to
/// `wait_secs` for its verdict. A command the runner has not settled by
/// then stays queued — it is delivered on the runner's next poll — and the
/// answer says so; a command the runner rejected is a failure.
async fn operator_command(
    client: &ApiClient,
    command: OperatorCommand,
    args: OperatorCommandArgs,
) -> Result<()> {
    let request = SubmitOperatorCommandRequest {
        command,
        idempotency_key: args
            .idempotency_key
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
        expected_generation: args.expected_generation,
    };
    let task_id = args.task_id;
    let accepted = client
        .control_operator_command(&task_id, &request)
        .await
        .map_err(|error| failure("The command was not accepted", error))?;
    let mut status = accepted.command;
    let command_id = status.command_id.clone();
    let name = status.command.describe();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(args.wait_secs);
    loop {
        match status.status {
            OperatorCommandStatus::Applied => {
                println!("The runner carried out the {name} ({command_id}).");
                return Ok(());
            }
            OperatorCommandStatus::Rejected => {
                return Err(CliError::failure(format!(
                    "The runner rejected the {name} ({command_id}): {}",
                    without_unsafe_chars(status.detail.as_deref().unwrap_or("no reason given"))
                )));
            }
            OperatorCommandStatus::Queued => {}
        }
        if std::time::Instant::now() >= deadline {
            println!(
                "The {name} ({command_id}) is queued: the runner has not confirmed it yet. \
                 It is delivered on the runner's next poll; follow it with `narsor task events \
                 {task_id}`."
            );
            return Ok(());
        }
        tokio::time::sleep(COMMAND_POLL_INTERVAL).await;
        let task = client
            .control_task(&task_id)
            .await
            .map_err(|error| failure(&format!("Could not load task '{task_id}'"), error))?;
        if let Some(current) = task
            .operator_commands
            .into_iter()
            .find(|view| view.command_id == command_id)
        {
            status = current;
        }
    }
}

/// The move the flags of `task move` ask for; clap guarantees exactly one.
fn move_target(
    before: Option<String>,
    after: Option<String>,
    top: bool,
    bottom: bool,
) -> Result<MoveTaskTarget> {
    let anchor = |id: String| {
        TaskId::parse(id).map_err(|error| CliError::failure(format!("Invalid task id: {error}")))
    };
    match (before, after, top, bottom) {
        (Some(id), None, false, false) => Ok(MoveTaskTarget::Before(anchor(id)?.to_string())),
        (None, Some(id), false, false) => Ok(MoveTaskTarget::After(anchor(id)?.to_string())),
        (None, None, true, false) => Ok(MoveTaskTarget::Top),
        (None, None, false, true) => Ok(MoveTaskTarget::Bottom),
        _ => Err(CliError::usage(
            "Give exactly one of --before, --after, --top and --bottom.",
        )),
    }
}

fn print_status(task: &TaskSummary) {
    println!("Lifecycle: {}", status_badge(task).text);
    if let Some(queue) = &task.queue {
        println!("Queue: {}", queue.message);
    }
}

fn print_event(event: &TaskEvent) {
    println!("{}", event_line(event));
}

/// `name=value` pairs into a JSON object; a value that reads as JSON is
/// taken as that.
fn parse_pairs(flag: &str, pairs: &[String]) -> Result<Map<String, Value>> {
    let mut values = Map::new();
    for pair in pairs {
        let (name, raw) = split_pair(flag, pair)?;
        let value = serde_json::from_str(raw).unwrap_or_else(|_| Value::String(raw.to_string()));
        values.insert(name.to_string(), value);
    }
    Ok(values)
}

/// What `--repository`, `--branch` and `--commit` chose, by workspace name;
/// every value is text.
pub(super) fn parse_workspaces(
    repositories: &[String],
    branches: &[String],
    commits: &[String],
) -> Result<BTreeMap<String, WorkspaceRequest>> {
    let mut workspaces: BTreeMap<String, WorkspaceRequest> = BTreeMap::new();
    let mut choose = |flag: &str, pairs: &[String], set: fn(&mut WorkspaceRequest, String)| {
        for pair in pairs {
            let (workspace, value) = split_pair(flag, pair)?;
            set(
                workspaces.entry(workspace.to_string()).or_default(),
                value.to_string(),
            );
        }
        Ok::<(), CliError>(())
    };
    choose("repository", repositories, |choice, id| {
        choice.repository = Some(id)
    })?;
    choose("branch", branches, |choice, branch| {
        choice.branch = Some(branch)
    })?;
    choose("commit", commits, |choice, commit| {
        choice.commit = Some(commit)
    })?;
    Ok(workspaces)
}

/// `name=value` of `--{flag}`, the name trimmed; a usage error otherwise.
pub(super) fn split_pair<'a>(flag: &str, pair: &'a str) -> Result<(&'a str, &'a str)> {
    pair.split_once('=')
        .map(|(name, raw)| (name.trim(), raw))
        .filter(|(name, _)| !name.is_empty())
        .ok_or_else(|| {
            CliError::usage(format!(
                "Invalid --{flag} '{pair}' — expected the form name=value."
            ))
        })
}

// ---------------------------------------------------------------------------
// backend, auth, controller
// ---------------------------------------------------------------------------

/// Runs one `narsor backend` command.
pub async fn backend(
    command: BackendCommand,
    target: &ServerTarget,
    state: &Path,
    flags: &Flags,
) -> Result<()> {
    let client = client(target, state, flags).await?;
    let action = match command {
        BackendCommand::Default { action } => action,
    };
    let view = match action.unwrap_or(DefaultBackendAction::Get) {
        DefaultBackendAction::Get => client.control_default_backend().await,
        DefaultBackendAction::Set { backend } => {
            client
                .control_set_default_backend(&SetDefaultBackendRequest {
                    backend_id: Some(backend),
                })
                .await
        }
        DefaultBackendAction::Reset => {
            client
                .control_set_default_backend(&SetDefaultBackendRequest { backend_id: None })
                .await
        }
    }
    .map_err(|error| failure("Default backend", error))?;
    println!("{}", default_backend_line(&view));
    println!("Effective: {}", view.effective);
    println!("Configured: {}", view.configured);
    println!(
        "Override: {}",
        view.override_backend
            .as_ref()
            .map_or("-".to_string(), ToString::to_string)
    );
    println!("Applies to tasks created from now on; existing tasks never move.");
    Ok(())
}

/// Runs one `narsor harness` command.
pub async fn harness(
    command: HarnessCommand,
    target: &ServerTarget,
    state: &Path,
    flags: &Flags,
) -> Result<()> {
    let client = client(target, state, flags).await?;
    let HarnessCommand::Default { action, json } = command;
    let selection = match action.unwrap_or(DefaultHarnessAction::Get) {
        DefaultHarnessAction::Get => client.harness_selection().await,
        DefaultHarnessAction::Set { harness } => client.set_harness_selection(&harness).await,
        DefaultHarnessAction::Reset => client.reset_harness_selection().await,
    }
    .map_err(|error| failure("Default harness", error))?;
    if json {
        println!("{}", json_output(&selection)?);
        return Ok(());
    }
    println!("{}", default_harness_line(&selection));
    println!("Effective: {}", without_unsafe_chars(&selection.effective));
    println!(
        "Configured: {}",
        without_unsafe_chars(&selection.configured)
    );
    println!(
        "Override: {}",
        selection
            .override_harness
            .as_deref()
            .map_or("-".to_string(), without_unsafe_chars)
    );
    println!(
        "Supported: {}",
        without_unsafe_chars(&selection.supported.join(", "))
    );
    Ok(())
}

/// `narsor-cli usage` — the subscription limits each harness last reported,
/// as text in local time or, with `json`, the server's whole answer.
pub async fn usage(json: bool, target: &ServerTarget, state: &Path, flags: &Flags) -> Result<()> {
    let client = client(target, state, flags).await?;
    print!("{}", usage_output(&client, json, chrono::Utc::now()).await?);
    Ok(())
}

/// What `narsor-cli usage` prints, read from `source`: the text, with the
/// time left counted from `now`, or with `json` the whole answer.
pub async fn usage_output(
    source: &dyn UsageSource,
    json: bool,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<String> {
    let response = source
        .read_usage()
        .await
        .map_err(|error| failure("Could not read the usage limits", error))?;
    if json {
        return Ok(format!("{}\n", json_output(&response)?));
    }
    Ok(usage_lines(&response, now, &chrono::Local)
        .into_iter()
        .map(|line| line.text + "\n")
        .collect())
}

/// Runs one `narsor auth` command.
pub async fn auth(
    command: AuthCommand,
    target: &ServerTarget,
    state: &Path,
    flags: &Flags,
) -> Result<()> {
    let command = match command {
        AuthCommand::Login {
            issuer,
            client_id,
            scopes,
            extra_params,
            redirect_uri,
            device,
            no_browser,
        } => {
            let options = LoginOptions {
                issuer,
                client_id,
                scopes,
                extra_params,
                redirect_uri,
                device,
                environment: FlowEnvironment::from_process(),
            };
            return login_command(target, options, no_browser).await;
        }
        AuthCommand::Logout => return logout_command(target).await,
        other => other,
    };
    let client = client(target, state, flags).await?;
    match command {
        AuthCommand::Login { .. } | AuthCommand::Logout => unreachable!("handled above"),
        AuthCommand::Claim { code } => match client.claim(code.trim()).await {
            Ok(owner) => {
                println!(
                    "This installation is owned by {} at {} (bound by {:?}).",
                    owner.subject, owner.issuer, owner.bound_by
                );
                Ok(())
            }
            Err(ClientError::NotFound) => Err(CliError::failure(
                "This control plane runs in trusted mode: there is no owner to claim.",
            )),
            Err(ClientError::Forbidden) => Err(CliError::failure(
                "Claim refused: the code is wrong or spent, or the installation already has an \
                 owner.",
            )),
            Err(error) => Err(failure("Claim failed", error)),
        },
        AuthCommand::Whoami => {
            let who = client
                .whoami()
                .await
                .map_err(|error| failure("Who am I", error))?;
            println!("Mode: {}", who.mode);
            if let (Some(issuer), Some(subject)) = (&who.issuer, &who.subject) {
                println!("Identity: {subject} at {issuer}");
            }
            println!("Owner: {}", if who.owner { "yes" } else { "no" });
            println!("Claimed: {}", if who.claimed { "yes" } else { "no" });
            if let Some(expires_at) = who.expires_at {
                println!("Token expires: {}", expires_at.to_rfc3339());
            }
            Ok(())
        }
    }
}

/// How long a login may take before it is given up.
const LOGIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

/// The remote server of `auth login` / `auth logout` and the login store.
fn login_target(target: &ServerTarget, what: &str) -> Result<(String, PathBuf)> {
    let server = crate::api::resolve_server(target)
        .map_err(CliError::failure)?
        .ok_or_else(|| {
            CliError::usage(format!(
                "auth {what} needs --server, NARSOR_SERVER or a connection profile"
            ))
        })?;
    let dir = login::default_login_dir().ok_or_else(|| {
        CliError::failure(
            "cannot find the cache directory for the login: set HOME or XDG_CACHE_HOME",
        )
    })?;
    Ok((server, dir))
}

async fn login_command(
    target: &ServerTarget,
    options: LoginOptions,
    no_browser: bool,
) -> Result<()> {
    let (server, dir) = login_target(target, "login")?;
    let open = move |url: &str| {
        if !no_browser {
            open_browser(url);
        }
    };
    let summary = login(&server, options, &dir, &open).await?;
    let subject = summary.subject.as_deref().unwrap_or("an unknown subject");
    let issuer = summary.issuer.as_deref().unwrap_or("an unknown issuer");
    println!("Signed in as {subject} at {issuer}.");
    if !summary.claimed {
        println!("This instance has no owner yet: run `narsor-cli auth claim <code>`.");
    }
    Ok(())
}

async fn logout_command(target: &ServerTarget) -> Result<()> {
    let (server, dir) = login_target(target, "logout")?;
    if logout(&server, &dir).await? {
        println!("Signed out of {server}.");
    } else {
        println!("Not signed in to {server}.");
    }
    Ok(())
}

/// Tries the desktop's browser; failures are ignored (the URL is printed).
fn open_browser(url: &str) {
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let _ = std::process::Command::new(opener)
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

/// The login configuration: the instance's, each given option replacing
/// its field (`--extra-param` merged by key).
async fn login_client(server: &str, options: &LoginOptions) -> Result<OidcClientConfig> {
    let published = login::fetch_client_config(server)
        .await
        .map_err(|error| CliError::failure(error.to_string()))?;
    let (issuer, client_id, mut scopes, mut extra, mut redirect_uri) = match published {
        Some(config) => (
            Some(config.issuer),
            Some(config.client_id),
            config.scopes,
            config.extra_params,
            config.redirect_uri,
        ),
        None => (None, None, Vec::new(), BTreeMap::new(), None),
    };
    let (Some(issuer), Some(client_id)) = (
        options.issuer.clone().or(issuer),
        options.client_id.clone().or(client_id),
    ) else {
        return Err(CliError::usage(format!(
            "{server} publishes no login configuration: pass --issuer and --client-id (and \
             --scope or --extra-param as your identity provider needs), or ask the \
             administrator to set server.oidc.client_id"
        )));
    };
    if !options.scopes.is_empty() {
        scopes = options
            .scopes
            .iter()
            .map(|scope| crate::config::parse_scope(scope))
            .collect::<std::result::Result<_, _>>()
            .map_err(|error| CliError::usage(format!("--scope: {error}")))?;
    }
    for item in &options.extra_params {
        let (key, value) = crate::config::parse_extra_param(item)
            .map_err(|error| CliError::usage(format!("--extra-param: {error}")))?;
        extra.insert(key, value);
    }
    if let Some(uri) = &options.redirect_uri {
        redirect_uri = Some(
            crate::config::parse_redirect_uri(uri)
                .map_err(|error| CliError::usage(format!("--redirect-uri: {error}")))?,
        );
    }
    Ok(OidcClientConfig {
        issuer,
        client_id,
        scopes,
        extra_params: extra,
        redirect_uri,
    })
}

/// `auth login` without the process environment: signs in to `server`,
/// stores the login in `login_dir`, and checks that the server accepts the
/// token. `open` gets the sign-in URL (it is also printed on stderr).
pub async fn login(
    server: &str,
    options: LoginOptions,
    login_dir: &Path,
    open: &(dyn Fn(&str) + Send + Sync),
) -> Result<LoginSummary> {
    let fail = |error: login::LoginError| CliError::failure(error.to_string());
    let client = login_client(server, &options).await?;
    let metadata = login::discover(&client.issuer).await.map_err(fail)?;
    let tokens =
        match login::choose_flow(options.device, &metadata, &options.environment).map_err(fail)? {
            login::LoginFlow::AuthorizationCode => {
                let remote = options.environment.ssh_session && !options.environment.display;
                let show = |url: &str| {
                    eprintln!("Open this URL to sign in:\n{url}");
                    if remote {
                        eprintln!(
                            "You are on SSH without a display and the identity provider offers \
                             no device code: the browser must reach the redirect on this host. \
                             Set a fixed port with --redirect-uri \
                             http://127.0.0.1:8400/callback (also registered at the provider) \
                             and forward it with ssh -L 8400:127.0.0.1:8400, or open the URL in \
                             a browser on this host."
                        );
                    }
                    open(url);
                };
                login::authorization_code_login(&metadata, &client, &show, LOGIN_TIMEOUT).await
            }
            login::LoginFlow::DeviceCode => {
                let show = |prompt: &login::DevicePrompt| match &prompt.verification_uri_complete {
                    Some(complete) => eprintln!(
                        "Open {complete} to sign in, or open {} and enter the code {}.",
                        prompt.verification_uri, prompt.user_code
                    ),
                    None => eprintln!(
                        "Open {} and enter the code {} to sign in.",
                        prompt.verification_uri, prompt.user_code
                    ),
                };
                login::device_login(&metadata, &client, &show, LOGIN_TIMEOUT).await
            }
        }
        .map_err(fail)?;
    let path = login::login_path(login_dir, server).map_err(fail)?;
    let scopes = if client.scopes.is_empty() {
        login::DEFAULT_SCOPES
            .iter()
            .map(|scope| scope.to_string())
            .collect()
    } else {
        client.scopes.clone()
    };
    login::save_login(
        &path,
        &login::StoredLogin {
            server_url: server.to_string(),
            issuer: metadata.issuer.clone(),
            client_id: client.client_id.clone(),
            token_endpoint: metadata.token_endpoint.clone(),
            revocation_endpoint: metadata.revocation_endpoint.clone(),
            scopes,
            tokens,
        },
    )
    .map_err(fail)?;
    let api = ApiClient::remote(server, TokenSource::Login(path))
        .map_err(|error| failure("Login", error))?;
    match api.whoami().await {
        Ok(who) => Ok(LoginSummary {
            issuer: who.issuer,
            subject: who.subject,
            owner: who.owner,
            claimed: who.claimed,
        }),
        Err(ClientError::Unauthorized) => Err(CliError::failure(format!(
            "Signed in, but {server} rejects the token: check that the access token's \
             audience is server.oidc.audience (scopes or extra parameters of the login \
             configuration)."
        ))),
        Err(error) => Err(failure("Signed in, but who am I", error)),
    }
}

/// `auth logout`: revokes the refresh token when the issuer can (a failure
/// is only warned about) and deletes the login. `false` when there was none.
pub async fn logout(server: &str, login_dir: &Path) -> Result<bool> {
    let fail = |error: login::LoginError| CliError::failure(error.to_string());
    let path = login::login_path(login_dir, server).map_err(fail)?;
    let Some(stored) = login::load_login(&path).map_err(fail)? else {
        return Ok(false);
    };
    if let Err(error) = login::revoke_login(&stored).await {
        eprintln!("Warning: the refresh token was not revoked: {error}");
    }
    login::remove_login(&path).map_err(fail)
}

/// Runs one operator `narsor-cli controller` command.
pub async fn controller_admin(
    command: ControllerAdminCommand,
    target: &ServerTarget,
    state: &Path,
    flags: &Flags,
) -> Result<()> {
    let client = client(target, state, flags).await?;
    match command {
        ControllerAdminCommand::EnrollCode {
            backend,
            name,
            ttl_secs,
            accept_workstation_risk,
        } => {
            let request = CreateEnrollmentRequest {
                name,
                ttl_secs,
                accept_workstation_risk,
            };
            let code = client
                .create_enrollment(&backend, &request)
                .await
                .map_err(|error| failure("Could not create an enrollment code", error))?;
            if accept_workstation_risk {
                eprintln!("WARNING: {WORKSTATION_RISK}.");
            }
            println!("Enrollment code: {}", code.enrollment_code);
            println!("Backend: {}", code.backend_id);
            println!("Expires: {}", code.expires_at.to_rfc3339());
            eprintln!(
                "Shown once. Hand it to the controller as NARSOR_ENROLLMENT_CODE; it is spent on \
                 first use."
            );
            Ok(())
        }
        ControllerAdminCommand::List => {
            let listing = client
                .controllers()
                .await
                .map_err(|error| failure("Could not list the controllers", error))?;
            let now = chrono::Utc::now();
            if listing.controllers.is_empty() {
                println!("No controllers.");
            }
            for controller in &listing.controllers {
                let state = match (controller.revoked_at, controller.holds_lease) {
                    (Some(at), _) => format!("revoked {} ago", age(now, at)),
                    (None, true) => "holds the lease".to_string(),
                    (None, false) => "no lease".to_string(),
                };
                println!(
                    "{:<40} {:<14} {:<20} heartbeat {}",
                    controller.controller_id,
                    controller.backend_id,
                    state,
                    controller
                        .last_heartbeat_at
                        .map_or("never".to_string(), |at| format!("{} ago", age(now, at)))
                );
            }
            Ok(())
        }
        ControllerAdminCommand::Revoke { controller_id } => {
            let view = client
                .revoke_controller(&controller_id)
                .await
                .map_err(|error| failure("Could not revoke the controller", error))?;
            println!(
                "Revoked controller {} of backend {}; its lease is fenced.",
                view.controller_id, view.backend_id
            );
            Ok(())
        }
    }
}
