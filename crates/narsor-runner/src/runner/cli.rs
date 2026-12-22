//! `narsor-runner`: the entry point a backend starts in a task workload.
//!
//! # Invocation contract (for controllers)
//!
//! ```text
//! narsor-runner --task-id <id> --task-storage <dir> --incarnation <id> \
//!               --control-plane <url> --credential-file <file> \
//!               [--launch-digest <sha256:...>] [--environment-digest <sha256:...>] \
//!               [--secrets-dir <dir>] \
//!               [--home private|host] [--codex-home <dir>] \
//!               [--claude-config-dir <dir>] [--claude-profile-source <dir>]
//!               [--home-source <source>=<target>]...
//!               [--deliver-secret <name>=env:<VAR>|file:<path>]...
//!               [--pinned-git-credential-only] [--read-only]
//!               [--ssh-forget-command <text> [--ssh-known-host <line>]...]
//! ```
//!
//! * `--task-storage` — the task's persistent volume (R9). Holds the Engine
//!   state, the workspace and the private HOME, nothing else.
//! * `--launch-digest` — the content digest of the task's `TaskLaunchSpec`
//!   that the controller checked. Required on the first start: the runner
//!   then fetches the spec from the control plane with its credential and
//!   accepts it only when its recomputed content digest equals this one.
//!   Afterwards the copy on storage is used, and it must have this digest
//!   too. No launch spec is ever mounted (R5). For a spec whose environment
//!   the controller assembled it is the digest of the task definition only.
//! * `--environment-digest` — the identity of the environment the
//!   controller assembled (or checked, when it was pinned before). Required
//!   with a spec whose environment the controller assembles: its environment
//!   must have exactly this identity, on the fetched spec and on the
//!   storage's copy.
//! * `--credential-file` — the incarnation's runner credential, mounted
//!   read-only *outside* the task storage and re-read after a refusal.
//! * `--secrets-dir` — read-only, outside the task storage, one file per
//!   secret reference name (R19).
//! * `--incarnation` — the identity the credential was issued for.
//! * `--home` — `private` (the default) points HOME at the task storage;
//!   `host` keeps the HOME the runner was started with, harness logins
//!   included. Read on every start: it is the backend's setting, not the
//!   task's.
//! * `--codex-home`, `--claude-config-dir` — the harness configuration
//!   directories, exported as `CODEX_HOME` and `CLAUDE_CONFIG_DIR`.
//! * `--claude-profile-source` — the Claude Code profile (in Kubernetes the
//!   read-only mount of the profile Secret) merged into Claude's work
//!   directory before every start; see [`super::profile`].
//! * `--home-source` — repeatable: a read-only file or directory copied over
//!   `<target>` (relative to the private HOME) at every start, replacing
//!   what was there; see [`super::home_sources`]. Refused with `--home host`.
//! * `--deliver-secret` — repeatable: a file of `--secrets-dir` delivered
//!   as an environment variable or a file below the private HOME, beside
//!   the secrets the task's environment names; see [`super::secrets`].
//!
//! * `--pinned-git-credential-only` — a Git workspace is cloned with none of
//!   the user's own git configuration, SSH keys or agent, over `https`
//!   only; the pinned credential is the only one (a local controller of a
//!   control plane it does not trust sets it, R17).
//!
//! * `--ssh-forget-command`, `--ssh-known-host` — the controller owns the
//!   SSH host keys of the clone (Docker, Kubernetes, a control plane beyond
//!   this machine): each `--ssh-known-host` is one known-hosts line it
//!   recorded for a host of the task's repositories, and `ssh` accepts no
//!   other host key (`StrictHostKeyChecking=yes`). The forget command text
//!   (followed by the host) goes into a host key problem. Without them the
//!   user's own SSH setup checks host keys.
//!
//! * `--read-only` — the runner only answers reads of the storage and
//!   changes nothing on it; see [`super::reader`]. It takes the same lock, so
//!   it never runs beside a runner that works on the storage.
//!
//! Inherited `ANTHROPIC_API_KEY`, `OPENAI_API_KEY` and `CODEX_API_KEY` are
//! dropped, so a harness keeps to its subscription login; a task that wants
//! a key gets it as an `env` secret.
//!
//! Exit codes, which a controller may read off the terminated workload:
//!
//! | code | meaning |
//! |------|---------|
//! | 0 | paused at an acknowledged safe point, or stopped by the control plane |
//! | 1 | an error the runner could not report as a problem (storage, I/O) |
//! | 2 | invalid invocation (clap) |
//! | [`EXIT_PROBLEM`] | the runner could not work and reported why (base image, secret, initialization, launch spec) |
//! | [`EXIT_OWNER_DECISION`] | the storage was left by an unexpected stop and no newer launch generation (the owner's or the resume policy's) authorizes recovering it |
//!
//! The runner reads application configuration for its own runtime settings;
//! task workflows and repositories still come only from the launch spec.

use std::path::PathBuf;

use clap::Args;

use crate::domain::TaskId;

use super::home_sources::HomeSource;
use super::secrets::SecretGrant;
use super::{
    run, BaseImageContract, HarnessHome, HomeMode, ProcessEnvironment, RunnerConfig, RunnerError,
    RunnerExit, RunnerTiming, PROBLEM_OWNER_DECISION,
};

/// The runner could not work and said why (a [`narsor_protocol::controller::RunnerProblem`]).
pub const EXIT_PROBLEM: i32 = 3;

/// The runner refused to touch storage left by an unexpected stop.
pub const EXIT_OWNER_DECISION: i32 = 4;

/// Runner exited successfully at an acknowledged safe point.
const EXIT_SUCCESS: i32 = 0;
/// Runner could not complete its work or report a problem.
const EXIT_FAILURE: i32 = 1;
/// Runner invocation did not contain a valid task identifier.
const EXIT_USAGE: i32 = 2;

/// Arguments of `narsor-runner`.
#[derive(Debug, Clone, Args)]
pub struct RunnerArgs {
    /// Optional explicit application configuration file.
    #[arg(long, value_name = "FILE")]
    pub config: Option<PathBuf>,

    /// Checks the configuration, prints the report as JSON and exits 0 (no
    /// problem) or 1, without starting anything (`narsor-cli config show`).
    /// The task arguments are not needed then.
    #[arg(long, hide = true)]
    pub check_config: bool,

    /// The task this runner works for.
    #[arg(long, value_name = "TASK_ID", required_unless_present = "check_config")]
    pub task_id: Option<String>,

    /// Where the task storage is mounted.
    #[arg(
        long,
        value_name = "DIRECTORY",
        required_unless_present = "check_config"
    )]
    pub task_storage: Option<PathBuf>,

    /// The content digest of the task's launch spec the controller checked;
    /// required on the first start, when the spec is fetched.
    #[arg(long, value_name = "DIGEST")]
    pub launch_digest: Option<String>,

    /// The identity of the environment the controller assembled; required
    /// with a spec whose environment the controller assembles.
    #[arg(long, value_name = "DIGEST")]
    pub environment_digest: Option<String>,

    /// The control plane's base URL, e.g. `https://narsor.example`.
    #[arg(long, value_name = "URL", required_unless_present = "check_config")]
    pub control_plane: Option<String>,

    /// The read-only file holding this incarnation's runner credential.
    #[arg(long, value_name = "FILE", required_unless_present = "check_config")]
    pub credential_file: Option<PathBuf>,

    /// The read-only directory of mounted secrets.
    #[arg(long, value_name = "DIRECTORY")]
    pub secrets_dir: Option<PathBuf>,

    /// The incarnation the credential was issued for.
    #[arg(long, value_name = "ID", required_unless_present = "check_config")]
    pub incarnation: Option<String>,

    /// Where HOME points for every action: the task storage, or the host's.
    #[arg(long, value_enum, value_name = "MODE", default_value_t = HomeMode::Private)]
    pub home: HomeMode,

    /// `codex`'s configuration directory (`CODEX_HOME`).
    #[arg(long, value_name = "DIRECTORY")]
    pub codex_home: Option<PathBuf>,

    /// Claude Code's configuration directory (`CLAUDE_CONFIG_DIR`).
    #[arg(long, value_name = "DIRECTORY")]
    pub claude_config_dir: Option<PathBuf>,

    /// The Claude Code profile merged into Claude's work directory before
    /// every start (in Kubernetes, the read-only profile Secret mount).
    #[arg(long, value_name = "DIRECTORY")]
    pub claude_profile_source: Option<PathBuf>,

    /// A file of `--secrets-dir` to deliver beside the secrets the task's
    /// environment names, as `<name>=env:<VARIABLE>` or
    /// `<name>=file:<path relative to HOME>`; repeatable.
    #[arg(long = "deliver-secret", value_name = "NAME=env:VAR|file:PATH")]
    pub secret_grants: Vec<SecretGrant>,

    /// A read-only file or directory copied over a target relative to the
    /// private HOME at every start, as `<source>=<target>`; repeatable.
    #[arg(long = "home-source", value_name = "SOURCE=TARGET")]
    pub home_sources: Vec<HomeSource>,

    /// Only answer reads of the storage (conversation pages, events, the
    /// conductor's chat) and change nothing on it: no preparation,
    /// initialization, session, snapshot or work. `--launch-digest`,
    /// `--secrets-dir`, `--home`, the harness directories, the home sources
    /// and the granted secrets are ignored.
    #[arg(long)]
    pub read_only: bool,

    /// Clone a Git workspace with none of the user's own git configuration
    /// or credentials, over https only: the pinned credential is the only
    /// one.
    #[arg(long)]
    pub pinned_git_credential_only: bool,

    /// The command, followed by the host, that forgets an SSH host key the
    /// controller recorded. Given by a controller that owns the host keys:
    /// the clone then accepts only the `--ssh-known-host` keys.
    #[arg(long, value_name = "TEXT")]
    pub ssh_forget_command: Option<String>,

    /// One known-hosts line the controller recorded for a host of the
    /// task's repositories; repeatable.
    #[arg(
        long = "ssh-known-host",
        value_name = "LINE",
        requires = "ssh_forget_command"
    )]
    pub ssh_known_hosts: Vec<String>,

    /// Long-poll wait in seconds (the control plane caps it).
    #[arg(long, value_name = "SECONDS", default_value_t = 25, hide = true)]
    pub poll_wait_secs: u64,

    /// Shortest retry delay in milliseconds after a failed request.
    #[arg(long, value_name = "MILLISECONDS", default_value_t = 500, hide = true)]
    pub retry_min_ms: u64,

    /// Longest retry delay in milliseconds.
    #[arg(
        long,
        value_name = "MILLISECONDS",
        default_value_t = 30_000,
        hide = true
    )]
    pub retry_max_ms: u64,

    /// Least time between change-driven snapshots, in milliseconds.
    #[arg(
        long,
        value_name = "MILLISECONDS",
        default_value_t = 1_000,
        hide = true
    )]
    pub report_interval_ms: u64,

    /// How long a runner that cannot work tries to report why, in seconds.
    #[arg(long, value_name = "SECONDS", default_value_t = 120, hide = true)]
    pub problem_report_secs: u64,
}

/// Runs the runner and maps its end onto the exit-code contract.
pub async fn run_command(args: RunnerArgs) -> i32 {
    if args.check_config {
        let resolved = resolve_configuration(args.config);
        let problems = narsor_exec::config::Problem::of_resolution(&resolved);
        narsor_exec::config::CheckReport::build("narsor-runner", &resolved, &problems)
            .print_and_exit();
    }
    let config = match runner_config(args) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("{error}");
            return EXIT_USAGE;
        }
    };

    std::env::remove_var(narsor_exec::config::AGENT_ARGS_ENV);
    exit_code(run(config, apply_environment).await)
}

/// The exit code of a runner that ended so (the table above); a problem or
/// an error is printed for whoever reads the workload's log.
fn exit_code(ended: Result<RunnerExit, RunnerError>) -> i32 {
    match ended {
        Ok(RunnerExit::PausedAtSafePoint) | Ok(RunnerExit::Stopped { .. }) => EXIT_SUCCESS,
        Ok(RunnerExit::Problem(problem)) => {
            eprintln!("runner problem ({}): {}", problem.code, problem.message);
            if problem.code == PROBLEM_OWNER_DECISION {
                EXIT_OWNER_DECISION
            } else {
                EXIT_PROBLEM
            }
        }
        Err(error) => {
            eprintln!("runner failed: {error}");
            EXIT_FAILURE
        }
    }
}

/// The runner's configuration from its arguments; an error names an
/// argument that is not valid.
pub fn runner_config(args: RunnerArgs) -> Result<RunnerConfig, String> {
    let task_id =
        TaskId::parse(&required(args.task_id, "--task-id")?).map_err(|error| error.to_string())?;
    let resolved = resolve_configuration(args.config);
    if !resolved.is_ok() {
        return Err(resolved
            .errors()
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("; "));
    }
    let defaults = RunnerTiming::default();
    Ok(RunnerConfig {
        task_id,
        storage: required(args.task_storage, "--task-storage")?,
        launch_digest: args.launch_digest,
        environment_digest: args.environment_digest,
        control_plane: required(args.control_plane, "--control-plane")?,
        credential_file: required(args.credential_file, "--credential-file")?,
        secrets_dir: args.secrets_dir,
        secret_grants: args.secret_grants,
        harness_home: HarnessHome {
            mode: args.home,
            codex_home: args.codex_home,
            claude_config_dir: args.claude_config_dir,
            claude_profile_source: args.claude_profile_source,
        },
        home_sources: args.home_sources,
        agent_args: resolved.agent_args(),
        conductor_profile: narsor_exec::conductor::ConductorProfile {
            model: resolved.conductor_model(),
            effort: resolved.conductor_effort(),
        },
        incarnation: required(args.incarnation, "--incarnation")?,
        timing: RunnerTiming {
            poll_wait: std::time::Duration::from_secs(args.poll_wait_secs),
            retry_min: std::time::Duration::from_millis(args.retry_min_ms),
            retry_max: std::time::Duration::from_millis(args.retry_max_ms),
            report_interval: std::time::Duration::from_millis(args.report_interval_ms),
            problem_report_deadline: std::time::Duration::from_secs(args.problem_report_secs),
            ..defaults
        },
        contract: BaseImageContract::default(),
        read_only: args.read_only,
        pinned_git_credential_only: args.pinned_git_credential_only,
        ssh_host_keys: args
            .ssh_forget_command
            .map(|forget_command| super::SshHostKeys {
                lines: args.ssh_known_hosts,
                forget_command,
            }),
    })
}

/// The runner's scope of the application configuration, from `file` (none:
/// the cascade) and the process environment.
fn resolve_configuration(file: Option<PathBuf>) -> narsor_exec::config::Resolved {
    narsor_exec::config::resolve::resolve(
        &narsor_exec::config::Flags {
            config: file,
            ..Default::default()
        },
        &narsor_exec::config::resolve::environment_from_process(),
        narsor_exec::config::Scope::RUNNER,
    )
}

/// An argument clap requires unless `--check-config` is given.
fn required<T>(value: Option<T>, flag: &str) -> Result<T, String> {
    value.ok_or_else(|| format!("{flag} is required"))
}

/// Sets the variables every action's child process inherits.
///
/// The one place the runner changes its own process environment, done
/// before the Engine starts any child: nothing else in the process reads
/// the environment concurrently at that point (the long-lived tasks are not
/// spawned yet), which is what makes `set_var` safe enough here.
fn apply_environment(environment: &ProcessEnvironment) {
    for name in environment.removed() {
        std::env::remove_var(name);
    }
    for (name, value) in environment.variables() {
        std::env::set_var(name, value);
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;

    #[derive(Debug, Parser)]
    struct Cli {
        #[command(flatten)]
        runner: RunnerArgs,
    }

    fn config(extra: &[&str]) -> RunnerConfig {
        let mut args = vec![
            "narsor-runner",
            "--task-id",
            "task-1",
            "--task-storage",
            "/task",
            "--control-plane",
            "http://control-plane",
            "--credential-file",
            "/credential",
            "--incarnation",
            "pod-1",
        ];
        args.extend_from_slice(extra);
        runner_config(Cli::try_parse_from(args).expect("valid arguments").runner)
            .expect("a configuration")
    }

    #[test]
    fn the_private_home_is_the_default() {
        let config = config(&[]);
        assert_eq!(config.harness_home, HarnessHome::default());
        assert_eq!(config.harness_home.mode, HomeMode::Private);
        assert_eq!(config.storage, std::path::PathBuf::from("/task"));
        assert!(!config.read_only);
        assert!(!config.pinned_git_credential_only);
    }

    #[test]
    fn a_controller_can_keep_the_clone_from_the_users_git_credentials() {
        assert!(config(&["--pinned-git-credential-only"]).pinned_git_credential_only);
    }

    #[test]
    fn host_keys_come_only_with_the_controllers_forget_command() {
        assert_eq!(config(&[]).ssh_host_keys, None);
        assert_eq!(
            config(&[
                "--ssh-forget-command",
                "narsor-cli ssh-host-key forget",
                "--ssh-known-host",
                "a.example ssh-ed25519 AAAAa",
                "--ssh-known-host",
                "[b.example]:2222 ssh-ed25519 AAAAb",
            ])
            .ssh_host_keys,
            Some(super::super::SshHostKeys {
                lines: vec![
                    "a.example ssh-ed25519 AAAAa".to_string(),
                    "[b.example]:2222 ssh-ed25519 AAAAb".to_string(),
                ],
                forget_command: "narsor-cli ssh-host-key forget".to_string(),
            })
        );
    }

    #[test]
    fn the_home_mode_and_the_harness_directories_come_from_the_arguments() {
        let config = config(&[
            "--home",
            "host",
            "--codex-home",
            "/srv/codex",
            "--claude-config-dir",
            "/srv/claude",
            "--claude-profile-source",
            "/srv/profile",
        ]);
        assert_eq!(
            config.harness_home,
            HarnessHome {
                mode: HomeMode::Host,
                codex_home: Some("/srv/codex".into()),
                claude_config_dir: Some("/srv/claude".into()),
                claude_profile_source: Some("/srv/profile".into()),
            }
        );
    }

    #[test]
    fn home_sources_are_repeatable() {
        let config = config(&[
            "--home-source",
            "/srv/skills=.claude/skills",
            "--home-source",
            "/srv/gitconfig=.gitconfig",
        ]);
        let targets: Vec<_> = config
            .home_sources
            .iter()
            .map(|source| (source.source.clone(), source.target.clone()))
            .collect();
        assert_eq!(
            targets,
            [
                ("/srv/skills".into(), ".claude/skills".into()),
                ("/srv/gitconfig".into(), ".gitconfig".into()),
            ]
        );
    }

    /// The exit-code contract a controller reads off a terminated workload.
    #[test]
    fn every_end_has_its_exit_code() {
        let problem = |code: &str| {
            Ok(RunnerExit::Problem(
                narsor_protocol::controller::RunnerProblem {
                    code: code.to_string(),
                    message: "why".to_string(),
                },
            ))
        };
        assert_eq!(exit_code(Ok(RunnerExit::PausedAtSafePoint)), EXIT_SUCCESS);
        assert_eq!(
            exit_code(Ok(RunnerExit::Stopped { clean: false })),
            EXIT_SUCCESS
        );
        for code in [
            super::super::PROBLEM_BASE_IMAGE,
            super::super::PROBLEM_INITIALIZATION,
            super::super::PROBLEM_READER_UNAVAILABLE,
        ] {
            assert_eq!(exit_code(problem(code)), EXIT_PROBLEM, "{code}");
        }
        assert_eq!(
            exit_code(problem(PROBLEM_OWNER_DECISION)),
            EXIT_OWNER_DECISION
        );
        assert_eq!(
            exit_code(Err(RunnerError::StorageBusy("/task".into()))),
            EXIT_FAILURE
        );
    }

    #[test]
    fn an_invalid_task_id_is_a_usage_error() {
        let args = Cli::try_parse_from([
            "narsor-runner",
            "--task-id",
            "not a task id",
            "--task-storage",
            "/task",
            "--control-plane",
            "http://control-plane",
            "--credential-file",
            "/credential",
            "--incarnation",
            "pod-1",
        ])
        .unwrap();
        assert!(runner_config(args.runner).is_err());
    }
}
