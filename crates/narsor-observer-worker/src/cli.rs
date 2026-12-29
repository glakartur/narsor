//! The flags of `narsor-observer-worker` and its start.
//!
//! The worker talks to the control plane with the key the server hands it
//! in [`OBSERVER_WORKER_KEY_ENV`] or through `--credential-file`, never with
//! an owner's token: the key claims runs and reports their results, nothing
//! else. The worker reads no configuration file: its flags and the key are
//! all it needs.

use std::path::PathBuf;

use clap::Parser;
use narsor_api_client::api::{ApiClient, ClientError, TokenSource};
use narsor_model::domain::{SecretDelivery, SecretGrant};
use narsor_protocol::controller::{is_automation_secret_env, OBSERVER_WORKER_KEY_ENV};
use narsor_shared::home_files::mirror_secrets;

use crate::worker::{
    check_secrets_dir, current_uid, inheritable_environment, ProcessRunner, ScriptUser, Worker,
    WorkerOptions, CLAIM_PAUSE,
};

/// The program's exit code on success.
pub const EXIT_SUCCESS: i32 = 0;
/// The exit code of a failure while running.
pub const EXIT_FAILURE: i32 = 1;
/// The exit code of a wrong call (flags, a missing key).
pub const EXIT_USAGE: i32 = 2;
pub use narsor_protocol::controller::EXIT_CREDENTIAL_REFUSED;

/// `narsor-observer-worker`.
#[derive(Debug, Parser)]
#[command(
    name = "narsor-observer-worker",
    version = narsor_protocol::VERSION,
    about = "Claims the observer runs the control plane has due and executes their scripts \
             in a clean environment. narsor-server starts it, with --server and the key in \
             NARSOR_OBSERVER_WORKER_KEY or --credential-file."
)]
pub struct WorkerArgs {
    /// The control plane's URL, for the worker and its scripts.
    #[arg(long, value_name = "URL")]
    pub server: String,

    /// Read the worker credential from this file instead of the environment.
    #[arg(long, value_name = "FILE")]
    pub credential_file: Option<PathBuf>,

    /// The directory of the automations' secrets: one file per secret name,
    /// flat. Must be accessible to its owner only.
    #[arg(long, value_name = "DIRECTORY")]
    pub secrets_dir: Option<PathBuf>,

    /// Keep `--secrets-dir`, which is made for the worker alone, a copy of
    /// this directory: for a mounted Kubernetes Secret, whose directory
    /// cannot be closed to other users. Copied again before each claim.
    #[arg(long, value_name = "DIRECTORY", requires = "secrets_dir")]
    pub secrets_source: Option<PathBuf>,

    /// Hand this secret of `--secrets-dir` to every script, as an
    /// environment variable or as a file in HOME
    /// (`<name>=env:<VARIABLE>` or `<name>=file:<path relative to HOME>`;
    /// repeatable). While it has no value no script runs.
    #[arg(long, value_name = "SECRET", conflicts_with = "script_user")]
    pub deliver_secret: Vec<SecretGrant>,

    /// The mounted directory of a component with its files and its `start`
    /// script, which runs once before the first automation script
    /// (repeatable, in the order of the scripts). While one fails no
    /// automation script runs.
    #[arg(long, value_name = "DIRECTORY", conflicts_with = "script_user")]
    pub component_start: Vec<PathBuf>,

    /// Run scripts as this system user, which must not be able to read the
    /// secrets directory or the worker's environment. Required unless
    /// `--insecure-same-user` is given: isolation is the default.
    #[arg(
        long,
        value_name = "USER",
        required_unless_present = "insecure_same_user"
    )]
    pub script_user: Option<String>,

    /// Run scripts as the worker's own user, with the worker's environment
    /// (its `HOME`, `PATH` and logins; never a `NARSOR_*` variable), as a
    /// runner runs its agent. A script can then read the worker key (in
    /// /proc) and every observer's secrets: for a trial or a single-user
    /// machine, never in production.
    #[arg(long, conflicts_with = "script_user")]
    pub insecure_same_user: bool,

    /// Where to make the run directories (the system's temporary directory
    /// by default).
    #[arg(long, value_name = "DIRECTORY")]
    pub work_dir: Option<PathBuf>,

    /// The `PATH` of scripts (the directory of this program, where
    /// narsor-cli is installed too, then the system's directories, by
    /// default).
    #[arg(long, value_name = "PATH")]
    pub script_path: Option<String>,

    /// Claim once, handle what was due, and exit.
    #[arg(long)]
    pub once: bool,
}

/// Why the worker did not start or stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartError {
    /// A wrong call: [`EXIT_USAGE`].
    Usage(String),
    /// A failure: [`EXIT_FAILURE`].
    Failure(String),
    /// The worker's credential is no longer current.
    CredentialRefused(String),
}

impl StartError {
    /// The exit code of the error.
    pub fn exit_code(&self) -> i32 {
        match self {
            StartError::Usage(_) => EXIT_USAGE,
            StartError::Failure(_) => EXIT_FAILURE,
            StartError::CredentialRefused(_) => EXIT_CREDENTIAL_REFUSED,
        }
    }

    fn message(&self) -> &str {
        match self {
            StartError::Usage(message)
            | StartError::Failure(message)
            | StartError::CredentialRefused(message) => message,
        }
    }
}

/// Runs the worker until its stop and returns the exit code; prints the
/// reason of a failure on stderr.
pub async fn run(args: WorkerArgs) -> i32 {
    match serve(args).await {
        Ok(()) => EXIT_SUCCESS,
        Err(error) => {
            eprintln!("{}", error.message());
            error.exit_code()
        }
    }
}

async fn serve(args: WorkerArgs) -> Result<(), StartError> {
    let key = worker_key(
        std::env::var(OBSERVER_WORKER_KEY_ENV).ok(),
        args.credential_file.as_deref(),
    )?;
    let mut options = worker_options(&args)?;
    options.known_secrets.add(&key);
    let client = ApiClient::workload(&args.server, TokenSource::Static(key))
        .map_err(|error| failure("Cannot reach the control plane", error))?;
    let worker = Worker::new(client, ProcessRunner, options);
    tracing::info!(server = %args.server, "observer worker: started");
    worker
        .serve(args.once, CLAIM_PAUSE, shutdown_signal())
        .await
        .map_err(|stop| match stop {
            crate::worker::WorkerStop::CredentialRefused(error) => StartError::CredentialRefused(
                format!("The control plane refused the worker credential: {error}"),
            ),
            stop => StartError::Failure(stop.to_string()),
        })
}

/// The worker's options from its flags: checks the secrets directory and
/// the script user before anything runs.
pub fn worker_options(args: &WorkerArgs) -> Result<WorkerOptions, StartError> {
    if let (Some(source), Some(dir)) = (&args.secrets_source, &args.secrets_dir) {
        mirror_secrets(source, dir).map_err(|error| {
            StartError::Failure(format!(
                "Cannot copy the secrets of {} to {}: {error}",
                source.display(),
                dir.display()
            ))
        })?;
    }
    if let Some(dir) = &args.secrets_dir {
        check_secrets_dir(dir).map_err(StartError::Failure)?;
    }
    let mut options = WorkerOptions::new(args.server.clone());
    options.secrets_dir = args.secrets_dir.clone();
    options.secrets_source = args.secrets_source.clone();
    options.component_secrets = args.deliver_secret.clone();
    options.component_start = args.component_start.clone();
    if let Some(name) = &args.script_user {
        let user = ScriptUser::lookup(name).map_err(|error| {
            StartError::Failure(format!("Cannot run scripts as '{name}': {error}"))
        })?;
        if user.uid == current_uid() {
            return Err(StartError::Failure(format!(
                "Cannot run scripts as '{name}': it is the worker's own user, which holds \
                 the key and can read the secrets"
            )));
        }
        options.script_user = Some(user);
    } else if args.insecure_same_user {
        options.inherited_env =
            inheritable_environment(std::env::vars_os().filter_map(|(name, value)| {
                Some((name.into_string().ok()?, value.into_string().ok()?))
            }));
        tracing::warn!(
            "observer worker: --insecure-same-user: scripts run as the worker's own user and \
             can read the worker key and every observer's secrets; use --script-user outside \
             a trial"
        );
        eprintln!(
            "Warning: scripts run as the worker's own user (--insecure-same-user) and can read \
             the worker key and the secrets. Use --script-user in production."
        );
    } else {
        // clap requires one of the two; refuse rather than run unisolated.
        return Err(StartError::Usage(
            "narsor-observer-worker needs --script-user USER (or --insecure-same-user for a \
             trial)"
                .to_string(),
        ));
    }
    check_deliveries(&options)?;
    if let Some(dir) = &args.work_dir {
        options.work_dir = dir.clone();
    }
    if let Some(path) = &args.script_path {
        options.path = path.clone();
    }
    Ok(options)
}

/// Refuses a component secret in a variable that is the worker's to set, and
/// what needs HOME without one.
fn check_deliveries(options: &WorkerOptions) -> Result<(), StartError> {
    let mut needs_home = !options.component_start.is_empty();
    for secret in &options.component_secrets {
        match &secret.delivery {
            SecretDelivery::Env(variable) if !is_automation_secret_env(variable) => {
                return Err(StartError::Usage(format!(
                    "--deliver-secret {secret}: the worker does not hand the variable \
                     '{variable}' to a script"
                )));
            }
            SecretDelivery::Env(_) => {}
            SecretDelivery::File(_) => needs_home = true,
        }
    }
    if needs_home && options.home().is_none() {
        return Err(StartError::Usage(
            "--deliver-secret name=file:... and --component-start need HOME to be set".to_string(),
        ));
    }
    Ok(())
}

/// The key `narsor-server` handed the worker in [`OBSERVER_WORKER_KEY_ENV`]
/// or the mounted credential file. The worker never passes it on, not even
/// to a script of its own user.
pub fn worker_key(
    value: Option<String>,
    credential_file: Option<&std::path::Path>,
) -> Result<String, StartError> {
    let key = if let Some(path) = credential_file {
        std::fs::read_to_string(path).map_err(|error| {
            StartError::Failure(format!(
                "Cannot read the observer worker credential file '{}': {error}",
                path.display()
            ))
        })?
    } else {
        value.ok_or_else(|| {
            StartError::Usage(format!(
                "narsor-observer-worker needs the key narsor-server gives it in \
                 {OBSERVER_WORKER_KEY_ENV}, or --credential-file; enable the worker in the \
                 server's configuration instead of starting it by hand"
            ))
        })?
    };
    let key = key.trim();
    if key.is_empty() {
        return Err(StartError::Usage(format!(
            "narsor-observer-worker received an empty worker credential from \
             {OBSERVER_WORKER_KEY_ENV} or --credential-file"
        )));
    }
    Ok(key.to_string())
}

fn failure(what: &str, error: ClientError) -> StartError {
    StartError::Failure(format!("{what}: {error}"))
}

/// Resolves at `SIGTERM` (the server's stop) or Ctrl-C.
async fn shutdown_signal() {
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        () = terminate => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SERVER: [&str; 3] = [
        "narsor-observer-worker",
        "--server",
        "http://127.0.0.1:4100",
    ];

    #[test]
    fn the_worker_needs_a_script_user_unless_isolation_is_waived() {
        // Isolation is the default: no script user and no waiver is refused.
        assert!(WorkerArgs::try_parse_from(SERVER).is_err());
        let insecure =
            WorkerArgs::try_parse_from(SERVER.iter().copied().chain(["--insecure-same-user"]));
        assert!(insecure.is_ok());
        // The waiver and a script user contradict each other.
        let both = WorkerArgs::try_parse_from(SERVER.iter().copied().chain([
            "--insecure-same-user",
            "--script-user",
            "narsor-observer-script",
        ]));
        assert!(both.is_err());
    }

    #[test]
    fn task_image_scripts_do_not_inherit_worker_credential_paths() {
        let env = inheritable_environment([
            ("HOME".to_string(), "/home/narsor".to_string()),
            ("PATH".to_string(), "/opt/narsor/bin:/usr/bin".to_string()),
            (
                "NARSOR_OBSERVER_WORKER_CREDENTIAL_FILE".to_string(),
                "/run/secrets/worker-key".to_string(),
            ),
            ("NARSOR_SERVER".to_string(), "http://server".to_string()),
        ]);

        assert_eq!(
            env,
            vec![
                ("HOME".to_string(), "/home/narsor".to_string()),
                ("PATH".to_string(), "/opt/narsor/bin:/usr/bin".to_string()),
            ]
        );
    }

    #[test]
    fn the_worker_needs_the_server_url() {
        assert!(
            WorkerArgs::try_parse_from(["narsor-observer-worker", "--insecure-same-user"]).is_err()
        );
    }

    #[test]
    fn the_key_comes_from_the_server_or_a_credential_file() {
        let args = WorkerArgs::try_parse_from(SERVER.iter().copied().chain([
            "--insecure-same-user",
            "--credential-file",
            "/etc/narsor/credential",
        ]))
        .unwrap();
        assert_eq!(
            args.credential_file.as_deref(),
            Some(std::path::Path::new("/etc/narsor/credential"))
        );
        assert_eq!(
            worker_key(Some(" nsw.server.k ".to_string()), None),
            Ok("nsw.server.k".to_string())
        );
        for missing in [None, Some(String::new()), Some("  ".to_string())] {
            let error = worker_key(missing, None).unwrap_err();
            assert_eq!(error.exit_code(), EXIT_USAGE);
            assert!(error.message().contains(OBSERVER_WORKER_KEY_ENV));
        }
    }

    #[test]
    fn the_credential_file_is_read_and_trimmed() {
        let path = std::env::temp_dir().join(format!("narsor-worker-key-{}", uuid::Uuid::new_v4()));
        std::fs::write(&path, " nsw.worker.secret \n").unwrap();

        assert_eq!(
            worker_key(None, Some(&path)),
            Ok("nsw.worker.secret".to_string())
        );

        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_refused_credential_has_a_distinct_supervisor_exit_code() {
        let error = StartError::CredentialRefused("revoked".to_string());

        assert_eq!(error.exit_code(), EXIT_CREDENTIAL_REFUSED);
        assert_eq!(error.message(), "revoked");
    }

    #[test]
    fn the_flags_become_the_worker_options() {
        let root = std::env::temp_dir().join(format!("narsor-worker-{}", uuid::Uuid::new_v4()));
        let (source, secrets) = (root.join("source"), root.join("secrets"));
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(source.join("gitlab-token"), "glpat").unwrap();
        let args = WorkerArgs::try_parse_from(SERVER.iter().copied().chain([
            "--insecure-same-user",
            "--work-dir",
            "/var/tmp/obs",
            "--script-path",
            "/opt/bin:/bin",
            "--secrets-dir",
            secrets.to_str().unwrap(),
            "--secrets-source",
            source.to_str().unwrap(),
            "--deliver-secret",
            "gitlab-token=env:GITLAB_TOKEN",
            "--component-start",
            "/run/narsor/start/0",
        ]))
        .unwrap();

        let options = worker_options(&args).unwrap();

        assert_eq!(options.server, "http://127.0.0.1:4100");
        assert_eq!(options.work_dir, PathBuf::from("/var/tmp/obs"));
        assert_eq!(options.path, "/opt/bin:/bin");
        assert!(options.script_user.is_none());
        assert_eq!(options.secrets_dir.as_ref(), Some(&secrets));
        assert_eq!(options.secrets_source.as_ref(), Some(&source));
        assert_eq!(
            options.component_secrets,
            ["gitlab-token=env:GITLAB_TOKEN".parse().unwrap()]
        );
        assert_eq!(
            options.component_start,
            [PathBuf::from("/run/narsor/start/0")]
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    /// The Kubernetes controller hands the worker Pod the in-cluster
    /// service URL as given (`http://narsor-server.<ns>.svc:8081`), the
    /// same URL runners use: the worker must accept it and get as far as
    /// the network instead of refusing it as plain http.
    #[tokio::test]
    async fn the_worker_accepts_the_plain_http_url_the_controller_passes() {
        let path = std::env::temp_dir().join(format!("narsor-worker-key-{}", uuid::Uuid::new_v4()));
        std::fs::write(&path, "nsw.worker.secret\n").unwrap();
        let args = WorkerArgs::try_parse_from([
            "narsor-observer-worker",
            "--server",
            "http://narsor-server.ns.invalid:8081",
            "--credential-file",
            path.to_str().unwrap(),
            "--insecure-same-user",
            "--once",
        ])
        .unwrap();

        let error = serve(args).await.unwrap_err();

        std::fs::remove_file(path).unwrap();
        assert!(
            !error.message().contains("plain http") && !error.message().contains("Cannot reach"),
            "the worker refused the controller's URL: {}",
            error.message()
        );
    }

    #[test]
    fn the_worker_refuses_a_script_user_that_does_not_exist() {
        let args = WorkerArgs::try_parse_from(
            SERVER
                .iter()
                .copied()
                .chain(["--script-user", "narsor-no-such-user-7f3a"]),
        )
        .unwrap();

        let error = worker_options(&args).unwrap_err();

        assert_eq!(error.exit_code(), EXIT_FAILURE);
        assert!(error.message().contains("narsor-no-such-user-7f3a"));
    }
}
