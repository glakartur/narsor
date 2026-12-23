//! Command-line interface.
//!
//! The operator-facing half of narsor: validate a definition, start a
//! workflow, look at what is on disk, and answer a question a workflow asked.
//! Everything here is a thin shell around the library — argument parsing,
//! resolving the workflow definition, and formatting — so that every operation
//! reachable from the terminal is also reachable from the engine API (and, from
//! U10 on, from the TUI).
//!
//! # Two streams
//!
//! Command output goes to stdout, diagnostics and `tracing` logs to stderr.
//! That is what makes `narsor-cli list | grep paused` work. The TUI has its
//! own `narsor` entry point and log setup.
//!
//! # Exit codes are a contract
//!
//! CI is expected to branch on them, so they are fixed:
//!
//! | code | meaning |
//! |------|---------|
//! | [`EXIT_SUCCESS`] | the command did what it was asked |
//! | [`EXIT_FAILURE`] | the definition is invalid, the execution failed, or the store could not answer |
//! | [`EXIT_USAGE`]   | the invocation itself is wrong: bad flags, an unknown input, a missing required input |
//! | [`EXIT_PROPOSAL`] | `image check` only: a task image build or publication waits |
//!
//! A *failing workflow* is [`EXIT_FAILURE`], not a usage error: the engine ran
//! exactly as asked and the workflow ended in a failure terminal state.
//! Conversely a missing `--input` is [`EXIT_USAGE`], because nothing was run —
//! which is also the code clap itself returns for a malformed command line.

pub mod catalog_set;
pub mod catalog_set_text;
pub mod client_server;
pub mod commands;
pub mod control_text;
pub mod daemon;
pub mod harness_profile;
pub mod init;
pub mod observer_effect;
mod prompt;
pub mod queue;
pub mod queue_text;
pub mod remote;
pub mod task_registry;
pub mod task_text;

use std::path::PathBuf;

use clap::{Parser, Subcommand};

use crate::config::{Flags, Resolved, SettingKey};
use narsor_protocol::controller::RuntimeKind;

/// The command did what it was asked.
pub const EXIT_SUCCESS: i32 = 0;

/// A validation error, a failed execution, or an unreadable store.
pub const EXIT_FAILURE: i32 = 1;

/// The invocation itself was wrong.
pub const EXIT_USAGE: i32 = 2;

/// `image check`: a task image build or publication waits for the user.
pub const EXIT_PROPOSAL: i32 = 3;

/// The `narsor` command line.
#[derive(Debug, Parser)]
#[command(
    name = "narsor-cli",
    version = narsor_protocol::VERSION,
    about = "Narsor — an AI workflow orchestrator: validate definitions, run them, and inspect executions",
    disable_help_subcommand = true
)]
pub struct Cli {
    /// Narsor data directory (executions and workspaces).
    ///
    /// Deliberately without a clap `default_value`: with one, an unset flag and
    /// a flag set to the default value are indistinguishable, and answering
    /// "where did this value come from" (R8) needs them told apart. The
    /// built-in value lives in the settings registry instead
    /// ([`crate::config::SettingKey::built_in`]).
    #[arg(long, global = true, value_name = "DIRECTORY")]
    pub root: Option<PathBuf>,

    /// Configuration file to read instead of searching for one.
    ///
    /// Global, like `--root`, so that it also works after the subcommand. A
    /// path that is not there is a usage error rather than a fall-through to
    /// the next step of the cascade: the operator named this file.
    #[arg(long, global = true, value_name = "FILE")]
    pub config: Option<PathBuf>,

    /// The control plane to talk to, as an `https://` URL [env: NARSOR_SERVER].
    /// Without it and NARSOR_SERVER, commands use `client.server`, else the
    /// trusted local daemon of the state directory.
    ///
    /// `NARSOR_SERVER` is read by [`remote::server_target`], not by clap, so
    /// that `auth login` can tell the flag from the variable.
    #[arg(long, global = true, value_name = "URL")]
    pub server: Option<String>,

    /// A file holding the OIDC access token for `--server`, re-read after
    /// every `401`. `NARSOR_TOKEN` holds a fixed token instead.
    #[arg(long, global = true, env = "NARSOR_TOKEN_FILE", value_name = "FILE")]
    pub token_file: Option<PathBuf>,

    /// A command printing the OIDC access token for `--server`, run again
    /// after every `401`.
    #[arg(
        long,
        global = true,
        env = "NARSOR_TOKEN_COMMAND",
        value_name = "COMMAND"
    )]
    pub token_command: Option<String>,

    /// The subcommand to run.
    #[command(subcommand)]
    pub command: Command,
}

/// Everything the operator can ask for.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Checks a workflow definition and reports every violation at once.
    Validate {
        /// A YAML file, or the name of a workflow on the search path.
        #[arg(value_name = "WORKFLOW")]
        workflow: String,
    },

    /// Runs a workflow with the given inputs.
    Run {
        /// A YAML file, or the name of a workflow on the search path.
        #[arg(value_name = "WORKFLOW")]
        workflow: String,

        /// Workflow input, written `name=value` (may be given more than once).
        #[arg(long = "input", value_name = "NAME=VALUE")]
        inputs: Vec<String>,
    },

    /// Lists the executions stored in the data directory.
    List,

    /// Shows the current state, the status and what waits on the owner of
    /// one execution, as its task record holds them.
    ///
    /// With `--details`, also the context variables, the conductor's summary
    /// and activity, and the problem a failed step leaves: these are read
    /// from the task's storage through its runner — for a stopped task, a
    /// read-only runner started on demand, which can take a while.
    Show {
        /// The execution identifier.
        #[arg(value_name = "EXECUTION_ID")]
        execution_id: String,

        /// Also reads the context variables, the conductor's summary and
        /// activity, and a failed step's problem from the task's runner.
        #[arg(long)]
        details: bool,
    },

    /// Prints the event history of an execution.
    Events {
        /// The execution identifier.
        #[arg(value_name = "EXECUTION_ID")]
        execution_id: String,

        /// Follows new events until the execution stops.
        #[arg(long)]
        follow: bool,
    },

    /// Prints the step timeline of an execution: one line per attempt.
    ///
    /// The CLI counterpart of the TUI's task view axis (U7) — same
    /// [`crate::engine::build_timeline`] fold over the same event log, read
    /// directly from the store rather than through the embedded API, exactly
    /// like `events` already does (parity principle, not a shortcut).
    Steps {
        /// The execution identifier.
        #[arg(value_name = "EXECUTION_ID")]
        execution_id: String,
    },

    /// Prints one attempt's conversation record, in order, in full.
    ///
    /// The CLI counterpart of the TUI's task view content pane when it shows
    /// a conversation (U7). `ATTEMPT_ID` is the attempt's
    /// `action_execution_id`, as printed by `steps` or `events`.
    Conversation {
        /// The execution identifier.
        #[arg(value_name = "EXECUTION_ID")]
        execution_id: String,

        /// The attempt identifier (`action_execution_id`).
        #[arg(value_name = "ATTEMPT_ID")]
        attempt_id: String,
    },

    /// Delivers human input to a paused execution and resumes it.
    Input {
        /// The execution identifier.
        #[arg(value_name = "EXECUTION_ID")]
        execution_id: String,

        /// Form field value, written `name=value` (may be given more than once).
        #[arg(long = "field", value_name = "NAME=VALUE")]
        fields: Vec<String>,

        /// Output label chosen explicitly (when the action has no fields, or several).
        #[arg(long, value_name = "LABEL")]
        label: Option<String>,

        /// An artifact of the step's result, written `name=path`, when
        /// resolving a problem (may be given more than once).
        #[arg(long = "artifact", value_name = "NAME=PATH")]
        artifacts: Vec<String>,

        /// A context variable of the step's result, written `name=value`, when
        /// resolving a problem (may be given more than once). A value that
        /// reads as JSON (`3`, `true`, `["a"]`) is taken as that; anything
        /// else is text.
        #[arg(long = "variable", value_name = "NAME=VALUE")]
        variables: Vec<String>,

        /// A remark kept in the event log with the answer; with
        /// `--permission`, a message the agent reads along with the decision.
        #[arg(long, value_name = "TEXT")]
        comment: Option<String>,

        /// Resolve a Claude Code permission wait: deny, allow-exact,
        /// allow-group, or allow-pattern with `--pattern`.
        #[arg(long = "permission", value_name = "DECISION", value_parser = ["deny", "allow-exact", "allow-group", "allow-pattern"])]
        permission: Option<String>,

        /// Which denial in the pending request to resolve; every denial when
        /// omitted.
        #[arg(long = "denial-index")]
        denial_index: Option<usize>,

        /// With `--permission allow-pattern`: the Bash command or its
        /// beginning followed by `*` to allow for the rest of the task; `*`
        /// allows every Bash command.
        #[arg(long = "pattern", value_name = "TEXT")]
        pattern: Option<String>,

        /// Workflow file or name, for when it cannot be read back from the stored execution.
        #[arg(long = "file", value_name = "WORKFLOW")]
        file: Option<String>,
    },

    /// Lists, shows and ejects the workflow definitions that can be run by name.
    Workflow {
        /// What to do with the workflows.
        #[command(subcommand)]
        command: WorkflowCommand,
    },

    /// Manages the registry of repositories workflows name by id.
    Repo {
        /// What to do with the registry.
        #[command(subcommand)]
        command: RepoCommand,
    },

    /// Shows the configuration in force.
    Config {
        /// What to do with the configuration.
        #[command(subcommand)]
        command: ConfigCommand,
    },

    /// Creates or updates the Narsor configuration for a role (binaries are installed by the release installer).
    Init(init::InitOptions),

    /// Removes the Narsor configuration and data directory (used by the release installer's --uninstall --purge).
    Purge(init::PurgeOptions),

    /// Creates, inspects and steers remote tasks through the control plane.
    Task {
        /// What to do.
        #[command(subcommand)]
        command: remote::TaskCommand,
    },

    /// The queues of catalogue automations, read only: their automations,
    /// runs, errors and waiting gate episodes.
    Queue {
        /// What to do.
        #[command(subcommand)]
        command: queue::QueueCommand,
    },

    /// The shared catalog sets of the instance: their copy, updates and
    /// problems, and an update now.
    CatalogSet {
        /// What to do.
        #[command(subcommand)]
        command: catalog_set::CatalogSetCommand,
    },

    /// The default agent harness of the daemon: which agent CLI runs new
    /// agent steps.
    Harness {
        /// What to do.
        #[command(subcommand)]
        command: remote::HarnessCommand,
    },

    /// The subscription limits each agent harness last reported: the part
    /// used and when it resets.
    Usage {
        /// Prints the server's answer as JSON instead of text.
        #[arg(long)]
        json: bool,
    },

    /// Network-mode identity: sign in or out, claim the installation, see
    /// who you are.
    Auth {
        /// What to do.
        #[command(subcommand)]
        command: remote::AuthCommand,
    },

    /// Stops the local server through its discovery record.
    Daemon {
        /// The runner_state operation to perform.
        #[command(subcommand)]
        command: DaemonCommand,
    },

    /// Manages controller identities through the control plane.
    Controller(ControllerCli),

    /// Stores secrets on this computer for the tasks and for the automations
    /// of the local server.
    Secret {
        /// What to do with the secret.
        #[command(subcommand)]
        command: SecretCommand,
    },

    /// Lists, approves and withdraws the repository addresses a local
    /// controller serving a server on another machine may clone (its
    /// `approve` mode, `controller.local.remote_repositories`).
    RepositoryAddress {
        /// The state root of that controller. Default: that of a controller
        /// started by hand (`$XDG_STATE_HOME/narsor`).
        #[arg(long, value_name = "DIRECTORY")]
        state_root: Option<PathBuf>,
        /// What to do with the approvals.
        #[command(subcommand)]
        command: RepositoryAddressCommand,
    },

    /// Forgets an SSH host key the local controller recorded for the
    /// repository hosts of its tasks (after a host changed its key).
    SshHostKey {
        /// The state root of that controller. Default: that of a controller
        /// started by hand (`$XDG_STATE_HOME/narsor`).
        #[arg(long, value_name = "DIRECTORY")]
        state_root: Option<PathBuf>,
        /// What to do with the recorded keys.
        #[command(subcommand)]
        command: SshHostKeyCommand,
    },

    /// Checks, builds and publishes the task image of the instance.
    Image {
        /// What to do with the images.
        #[command(subcommand)]
        command: ImageCommand,
    },

    /// Manages the harness profile Secret of a Kubernetes backend with your
    /// own kubectl.
    HarnessProfile {
        /// What to do with the profile.
        #[command(subcommand)]
        command: harness_profile::HarnessProfileCommand,
    },
}

/// What `image` can do.
#[derive(Debug, Subcommand)]
pub enum ImageCommand {
    /// Compares the image of a runtime with the published one and shows what
    /// changed. Exit code 0: nothing to do; 3: a build or a publication
    /// waits; 1: a failure.
    Check {
        /// Check now, even when the last check is younger than
        /// `client.image.check_interval`, and accept what a catalog set
        /// changed: run its version scripts, let a build use its new
        /// secrets.
        #[arg(long)]
        force: bool,
        /// The runtime to check: `runner` (tasks) or `automation`
        /// (automation scripts). Default: both.
        #[arg(long, value_name = RUNTIMES)]
        runtime: Option<RuntimeKind>,
        /// The definition file to check (default:
        /// `{catalog}/runtime/runtime-<runtime>.yaml`).
        #[arg(long, value_name = "FILE", requires = "runtime")]
        definition: Option<PathBuf>,
    },
    /// Builds the image of a runtime for the controller of the instance and
    /// publishes it. For the runner, it then lists the stopped tasks that
    /// still use the older one.
    Build {
        /// The runtime to build: `runner` (tasks) or `automation`
        /// (automation scripts).
        #[arg(long, value_name = RUNTIMES)]
        runtime: RuntimeKind,
        /// Push to this registry prefix (`registry.example/team`). Default:
        /// the prefix of the last pushed build, else
        /// `client.image.registry`; needed only when the controller runs
        /// images from a registry.
        #[arg(long, value_name = "PREFIX")]
        push: Option<String>,
        /// The definition file to build (default:
        /// `{catalog}/runtime/runtime-<runtime>.yaml`).
        #[arg(long, value_name = "FILE")]
        definition: Option<PathBuf>,
    },
    /// Publishes a build that waits for publication.
    Publish {
        /// The runtime of the build: `runner` or `automation`.
        #[arg(long, value_name = RUNTIMES)]
        runtime: RuntimeKind,
    },
    /// Hides the proposed versions until another value shows up.
    Skip {
        /// The runtime of the versions: `runner` or `automation`.
        #[arg(long, value_name = RUNTIMES)]
        runtime: RuntimeKind,
    },
}

/// The values of `--runtime`, as the help and a usage error name them.
const RUNTIMES: &str = "runner|automation";

/// What `repository-address` can do.
#[derive(Debug, Subcommand)]
pub enum RepositoryAddressCommand {
    /// Lists the approved addresses and those tasks wait for, each with the
    /// host and port it leads to.
    List,
    /// Approves ADDRESS exactly as written: a task waiting for it starts.
    /// Any other text (a trailing `/`, another case) is another address.
    Approve {
        /// The repository address, as the controller printed it.
        #[arg(value_name = "ADDRESS")]
        address: String,
    },
    /// Withdraws the approval of ADDRESS: the next launch that clones it
    /// waits again.
    Withdraw {
        /// The repository address, as `list` shows it.
        #[arg(value_name = "ADDRESS")]
        address: String,
    },
}

/// What `ssh-host-key` can do.
#[derive(Debug, Subcommand)]
pub enum SshHostKeyCommand {
    /// Forgets every recorded key of HOST: the next launch of a task that
    /// clones from it records the key the host has now.
    Forget {
        /// The host: `host`, or `[host]:port` for another port than 22.
        #[arg(value_name = "HOST")]
        host: String,
    },
}

/// What `secret` can do.
#[derive(Debug, Subcommand)]
pub enum SecretCommand {
    /// Stores a secret for the tasks or for the automations of the local
    /// server, replacing an earlier value. The two values of one name are
    /// separate.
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
}

/// Controller identity management in `narsor-cli`.
#[derive(Debug, clap::Args)]
#[command(args_conflicts_with_subcommands = true, subcommand_negates_reqs = true)]
pub struct ControllerCli {
    /// Controller identity management commands.
    #[command(subcommand)]
    pub admin: Option<remote::ControllerAdminCommand>,
}

/// The daemon half of the command line.
#[derive(Debug, Subcommand)]
pub enum DaemonCommand {
    /// Sends a graceful stop signal (`SIGTERM`) to the running daemon.
    Stop,
}

/// The workflow half of the command line.
///
/// Every one of these honours `server.catalog`, because `{catalog}/workflows`
/// is one of the directories the resolver searches.
#[derive(Debug, Subcommand)]
pub enum WorkflowCommand {
    /// Lists every workflow reachable right now, overrides marked.
    List,

    /// Prints the YAML that would run, and says on stderr where it came from.
    Show {
        /// A YAML file, or the name of a workflow on the search path.
        #[arg(value_name = "WORKFLOW")]
        workflow: String,
    },

    /// Writes a built-in workflow out as a file that then takes precedence.
    Eject {
        /// The name of the built-in workflow.
        #[arg(value_name = "NAME")]
        name: String,

        /// Where to write it. Defaults to the user workflow directory.
        #[arg(long = "to", value_name = "DIRECTORY")]
        to: Option<PathBuf>,

        /// Overwrites a file that is already there.
        #[arg(long)]
        force: bool,
    },
}

/// The registry half of the command line.
///
/// The registry lives in `{catalog}/repositories/`, so every one of these
/// honours `server.catalog` — and the global `--root`, which sets it.
#[derive(Debug, Subcommand)]
pub enum RepoCommand {
    /// Registers a repository under an id workflows can name.
    Add {
        /// The identifier a workflow writes in `globals.workspaces.<name>.repository`.
        #[arg(value_name = "ID")]
        id: String,

        /// Anything `git clone` accepts: a URL or an absolute local path.
        #[arg(long, value_name = "URL|PATH")]
        remote: String,

        /// Human-readable name. Defaults to the id.
        #[arg(long, value_name = "NAME")]
        name: Option<String>,

        /// Where the repository is hosted. Inferred from the remote when omitted.
        #[arg(long, value_name = "PROVIDER")]
        provider: Option<String>,

        /// Branch used when a workflow declares no `ref` of its own; an explicit
        /// `ref` in the workflow takes precedence.
        #[arg(long = "default-branch", value_name = "BRANCH")]
        default_branch: Option<String>,

        /// Free-form note about what the repository is.
        #[arg(long, value_name = "TEXT")]
        description: Option<String>,
    },

    /// Lists the registered repositories, ordered by id.
    List,

    /// Shows every field of one registered repository.
    Show {
        /// The repository identifier.
        #[arg(value_name = "ID")]
        id: String,
    },

    /// Removes a repository from the registry.
    Remove {
        /// The repository identifier.
        #[arg(value_name = "ID")]
        id: String,
    },
}

impl Command {
    /// Whether this command runs on a configuration that did not hold up.
    ///
    /// Only `config show`, and only because it is the instrument for
    /// diagnosing exactly that: a diagnostic tool that stops working in the
    /// situation it exists for is no tool at all (D-D). It prints what it has,
    /// marks the settings that did not hold up, and still exits 1.
    ///
    /// Spelled out per variant rather than caught by `_`, so that a new
    /// subcommand has to decide rather than inherit — and so that the policy
    /// lives beside the commands it is about, where it can be tested without
    /// spawning the binary.
    pub fn runs_on_broken_config(&self) -> bool {
        match self {
            Command::Config { command } => match command {
                ConfigCommand::Show { .. } => true,
            },
            Command::Init(_) | Command::Purge(_) => true,
            // It reads no Narsor configuration: kubectl and the controller's
            // ConfigMap say everything it needs.
            Command::HarnessProfile { .. } => true,
            // It reads no Narsor configuration: the controller's state root
            // comes from its flag or the controller's own default.
            Command::RepositoryAddress { .. } => true,
            // The same for the recorded SSH host keys.
            Command::SshHostKey { .. } => true,
            Command::Validate { .. }
            | Command::Run { .. }
            | Command::List
            | Command::Show { .. }
            | Command::Events { .. }
            | Command::Steps { .. }
            | Command::Conversation { .. }
            | Command::Input { .. }
            | Command::Workflow { .. }
            | Command::Repo { .. }
            | Command::Task { .. }
            | Command::Harness { .. }
            | Command::Usage { .. }
            | Command::Auth { .. }
            | Command::Daemon { .. }
            | Command::Secret { .. }
            | Command::Image { .. }
            | Command::Queue { .. }
            | Command::CatalogSet { .. } => false,
            // Configured by its own flags and environment only, like the
            // runner: it reads no Narsor configuration file. Its operator
            // subcommands talk to a control plane and need none either.
            Command::Controller(_) => true,
        }
    }
}

/// What `config` can be asked for.
///
/// A group with a single verb, like [`Command::Workflow`] and
/// [`Command::Repo`], so that a later `config path` has somewhere to go.
#[derive(Debug, Subcommand)]
pub enum ConfigCommand {
    /// Prints every setting, its effective value and where that value came
    /// from.
    Show {
        /// How to print it.
        #[arg(long, value_name = "FORMAT", default_value = "table")]
        format: ConfigFormat,
    },
}

/// The shapes `config show` prints in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum ConfigFormat {
    /// Fixed-width columns, for pasting into a report.
    Table,
    /// A JSON document on stdout, for a script to read.
    Json,
}

/// The warning `narsor --remote` prints: the flag no longer selects a
/// mode, the one interface runs either way.
pub fn tui_remote_warning(remote: bool) -> Option<&'static str> {
    remote.then_some(
        "warning: `narsor --remote` is ignored; there is one interface, over the control \
         plane of the configured backend (use --server for a remote one)",
    )
}

/// Runs the parsed command line and returns the process exit code.
///
/// Nothing here panics on an operator mistake: every failure becomes a message
/// on stderr plus one of the three documented codes.
pub async fn run(cli: Cli, config: Resolved) -> i32 {
    // The resolved values, never the raw flag: each root is a setting now, and
    // a file or an environment variable may be the thing that set it.
    //
    // Handed out one at a time rather than as one root, because that is the
    // whole point: a subcommand that is given a root it does not use is a
    // subcommand that can write somewhere it has no business writing.
    // Built once, from the same raw flags `main` resolved `config` from
    // (`--root`/`--config`), for every command below that has to hand a
    // daemon it discovers-or-launches the same roots this process itself
    // resolved (`ensure_daemon_running`'s contract) — see `cli.root`/
    // `cli.config`'s own doc comments on why the raw flag, not the resolved
    // path, is what a spawned daemon's argv needs.
    let flags = Flags {
        root: cli.root.clone(),
        config: cli.config.clone(),
    };
    let target = remote::server_target(
        remote::ServerSources {
            flag: cli.server,
            env: std::env::var(remote::SERVER_ENV).ok(),
            config: config.text(SettingKey::ClientServer).map(str::to_string),
        },
        cli.token_file,
        cli.token_command,
    );
    let config_file = cli.config.clone();
    let state = config.state_dir().to_path_buf();
    let outcome = match cli.command {
        Command::Validate { workflow } => commands::validate(&config, &flags, &workflow).await,
        Command::Run { workflow, inputs } => {
            commands::run(&config, &flags, &workflow, &inputs).await
        }
        Command::List => commands::list(&state, &flags).await,
        Command::Show {
            execution_id,
            details,
        } => commands::show(&state, &flags, &execution_id, details).await,
        Command::Events {
            execution_id,
            follow,
        } => commands::events(&state, &flags, &execution_id, follow).await,
        Command::Steps { execution_id } => commands::steps(&state, &flags, &execution_id).await,
        Command::Conversation {
            execution_id,
            attempt_id,
        } => commands::conversation(&state, &flags, &execution_id, &attempt_id).await,
        Command::Input {
            execution_id,
            fields,
            label,
            artifacts,
            variables,
            comment,
            permission,
            denial_index,
            pattern,
            file,
        } => {
            let answer = commands::InputAnswer {
                fields,
                label,
                artifacts,
                variables,
                comment,
                permission,
                denial_index,
                pattern,
            };
            commands::input(&config, &flags, &execution_id, answer, file.as_deref()).await
        }
        Command::Workflow { command } => remote::workflow(command, &target, &state, &flags).await,
        Command::Repo { command } => remote::repo_admin(command, &target, &state, &flags).await,
        Command::Config { command } => match command {
            ConfigCommand::Show { format } => {
                commands::config_show(&config, flags.root.as_deref(), format)
            }
        },
        Command::Init(options) => init::run(options, config_file.as_deref()),
        Command::Purge(options) => init::purge(options, config_file.as_deref()),
        Command::Task { command } => {
            let observer_run = std::env::var(observer_effect::OBSERVER_RUN_ENV).ok();
            remote::task(command, &target, observer_run.as_deref(), &state, &flags).await
        }
        Command::Queue { command } => queue::queue(command, &target, &state, &flags).await,
        Command::CatalogSet { command } => {
            catalog_set::catalog_set(command, &target, &state, &flags).await
        }
        Command::Harness { command } => remote::harness(command, &target, &state, &flags).await,
        Command::Usage { json } => remote::usage(json, &target, &state, &flags).await,
        Command::Auth { command } => remote::auth(command, &target, &config, &state, &flags).await,
        Command::Controller(ControllerCli { admin, .. }) => match admin {
            Some(command) => remote::controller_admin(command, &target, &state, &flags).await,
            None => Err(commands::CliError::usage(
                "narsor-cli controller needs an operator subcommand (enroll-code, list, revoke)",
            )),
        },
        Command::Secret {
            command: SecretCommand::Set { name, runtime },
        } => commands::secret_set(&state, config.secrets_dir().as_deref(), runtime, &name),
        Command::RepositoryAddress {
            state_root,
            command,
        } => {
            let action = match command {
                RepositoryAddressCommand::List => commands::RepositoryAddressAction::List,
                RepositoryAddressCommand::Approve { address } => {
                    commands::RepositoryAddressAction::Approve(address)
                }
                RepositoryAddressCommand::Withdraw { address } => {
                    commands::RepositoryAddressAction::Withdraw(address)
                }
            };
            commands::repository_address(&action, state_root.as_deref())
        }
        Command::SshHostKey {
            state_root,
            command: SshHostKeyCommand::Forget { host },
        } => commands::ssh_host_key_forget(&host, state_root.as_deref()),
        Command::Image { command } => {
            commands::image(command, &target, &state, &flags, &config).await
        }
        Command::HarnessProfile { command } => harness_profile::harness_profile(command).await,
        Command::Daemon {
            command: DaemonCommand::Stop,
        } => daemon::stop_daemon(&flags),
    };

    match outcome {
        Ok(()) => EXIT_SUCCESS,
        Err(error) => {
            if !error.message.is_empty() {
                eprintln!("{}", error.message);
            }
            error.exit_code
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn select_step_parses_the_step_and_the_optional_note() {
        for (extra, expected) in [
            (vec!["--note", "use the new API"], Some("use the new API")),
            (vec![], None),
        ] {
            let mut argv = vec!["narsor-cli", "task", "select-step", "T", "implement"];
            argv.extend(extra);
            let cli = Cli::try_parse_from(argv).unwrap();
            let Command::Task {
                command: remote::TaskCommand::SelectStep { args, target, note },
            } = cli.command
            else {
                panic!("expected task select-step");
            };
            assert_eq!(args.task_id, "T");
            assert_eq!(target, "implement");
            assert_eq!(note.as_deref(), expected);
        }
    }

    #[test]
    fn backend_selection_is_gone_from_the_command_line() {
        // The server has one backend: choosing one is a usage error.
        for removed in [
            vec!["narsor-cli", "task", "create", "hello", "--backend", "k8s"],
            vec!["narsor-cli", "backend", "default"],
            vec!["narsor-cli", "controller", "enroll-code", "k8s"],
            // No consent to give: the trust scope it was for is gone.
            vec![
                "narsor-cli",
                "controller",
                "enroll-code",
                "--accept-workstation-risk",
            ],
            // The server role starts its own local controller.
            vec![
                "narsor-cli",
                "init",
                "--role",
                "server",
                "--backend-id",
                "workstation",
            ],
        ] {
            let error = Cli::try_parse_from(&removed).unwrap_err();
            assert_eq!(error.exit_code(), 2, "{removed:?}: {error}");
        }
        let cli =
            Cli::try_parse_from(["narsor-cli", "controller", "enroll-code", "--name", "kind"])
                .unwrap();
        assert!(matches!(
            cli.command,
            Command::Controller(ControllerCli {
                admin: Some(remote::ControllerAdminCommand::EnrollCode { .. }),
                ..
            })
        ));
    }

    #[test]
    fn the_connection_profile_commands_are_gone() {
        for removed in [
            vec!["narsor-cli", "connection-profile", "import", "profile.yaml"],
            vec!["narsor-cli", "connection-profile", "export"],
        ] {
            let error = Cli::try_parse_from(&removed).unwrap_err();
            assert_eq!(error.exit_code(), 2, "{removed:?}: {error}");
        }
    }

    #[test]
    fn an_entry_limit_says_how_to_decide() {
        let pending = serde_json::json!({
            "state_id": "fix",
            "instruction": "Krok 'fix' osiągnął limit wejść: 2/2.",
            "fields": [{
                "name": "entry_limit_decision",
                "type": "select",
                "options": ["continue", "reset_counter"],
                "required": false,
            }],
            "outputs": [{"label": "fixed"}, {"label": "manual_complete"}],
            "continuation": "entry_limit",
            "entry_limit": {"entries": 2, "max_entries": 2},
            "problem": {
                "reason": "entry limit reached (2/2)",
                "answers": [],
                "requirements": [{"label": "manual_complete", "variables": ["summary"], "artifacts": []}],
            },
        });
        let text = commands::pending_input_lines(&pending).join("\n");
        assert!(
            text.contains("Entry limit: step 'fix' entered 2/2 times."),
            "{text}"
        );
        assert!(
            text.contains("--field entry_limit_decision=continue"),
            "{text}"
        );
        assert!(
            text.contains("--field entry_limit_decision=reset_counter"),
            "{text}"
        );
        assert!(text.contains("Or choose an output with --label"), "{text}");
        assert!(text.contains("    --label fixed"), "{text}");
        assert!(
            text.contains("    --label manual_complete\n        requires --variable summary=…"),
            "{text}"
        );
        assert!(!text.contains("Resolve with --label"), "{text}");
    }

    #[test]
    fn a_gate_after_an_agent_prints_its_reason_and_required_values() {
        let pending = serde_json::json!({
            "state_id": "review",
            "instruction": "Review the plan.",
            "reason": "Plan blocked\u{1b}[31m by the migration.",
            "required_values": [
                {"name": "plan_blocker", "kind": "variable", "value": "No decision yet.\nAsk the owner."},
                {"name": "plan_doc", "kind": "artifact", "value": "docs/plan.md"},
            ],
            "outputs": [{"label": "approve"}],
        });
        let text = commands::pending_input_lines(&pending).join("\n");
        assert!(
            text.contains("\n  Reason: Plan blocked[31m by the migration.\n"),
            "{text}"
        );
        assert!(
            text.contains(
                "\n  Required values:\n    plan_blocker (variable): No decision yet.\n      Ask the owner.\n    plan_doc (artifact): docs/plan.md\n"
            ),
            "{text}"
        );
    }

    #[test]
    fn a_pattern_goes_only_with_allow_pattern_and_the_comment_reaches_the_agent() {
        use narsor_protocol::api::PermissionGrantScopeDto;
        let decision =
            commands::permission_decision(Some("allow-pattern"), None, Some("npm run *"), None)
                .unwrap()
                .unwrap();
        assert_eq!(decision.scope, Some(PermissionGrantScopeDto::Pattern));
        assert_eq!(decision.pattern.as_deref(), Some("npm run *"));

        let denied =
            commands::permission_decision(Some("deny"), Some(1), None, Some("Use cargo build."))
                .unwrap()
                .unwrap();
        assert_eq!(denied.scope, None);
        assert_eq!(denied.denial_index, Some(1));
        assert_eq!(denied.message.as_deref(), Some("Use cargo build."));

        assert!(commands::permission_decision(None, None, None, None)
            .unwrap()
            .is_none());
        for (permission, pattern) in [
            (Some("allow-pattern"), None),
            (Some("allow-exact"), Some("*")),
            (None, Some("*")),
        ] {
            assert!(
                commands::permission_decision(permission, None, pattern, None).is_err(),
                "{permission:?} {pattern:?}"
            );
        }
    }

    #[test]
    fn diagnostics_profiles_and_installer_run_on_a_broken_configuration() {
        // D-D. Asserted here rather than by spawning the binary, which is the
        // point of the policy living beside the commands.
        assert!(Command::Config {
            command: ConfigCommand::Show {
                format: ConfigFormat::Table
            }
        }
        .runs_on_broken_config());
        assert!(Command::Init(init::InitOptions::default()).runs_on_broken_config());
        // The queue commands talk to the configured control plane; the
        // worker is a program of its own (narsor-observer-worker, D20), and
        // the observer management commands are gone (R22).
        let owner = Cli::try_parse_from(["narsor-cli", "queue", "list"]).unwrap();
        assert!(!owner.command.runs_on_broken_config());
        for removed in [
            vec!["narsor-cli", "observer", "list"],
            vec!["narsor-cli", "observer", "worker", "--insecure-same-user"],
        ] {
            assert!(Cli::try_parse_from(removed).is_err());
        }

        for command in [
            Command::List,
            Command::Validate {
                workflow: "any".to_string(),
            },
            Command::Run {
                workflow: "any".to_string(),
                inputs: Vec::new(),
            },
        ] {
            assert!(
                !command.runs_on_broken_config(),
                "{command:?} must refuse to start on a configuration it cannot use"
            );
        }
    }
}
