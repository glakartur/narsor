//! `narsor-controller`: the environment controller of one backend, run next
//! to it (R3-R5, R37; KTD1, KTD6). One subcommand per backend kind, each
//! with its own arguments and `--help`:
//!
//! ```text
//! narsor-controller kubernetes --control-plane <url> --credential-file <file> \
//!                   --kubernetes-config <file> \
//!                   [--namespace <ns>] [--api-server <url> --token-file <file> --ca-file <file>]
//!
//! narsor-controller local --control-plane <url> [--state-root <dir>] --work-root <dir> …
//! ```
//!
//! The connection arguments ([`ConnectionArgs`]) are shared by every
//! backend and read the same `NARSOR_*` variables. The one-time enrollment
//! code never travels on the command line, where every user of the machine
//! can read it: it comes from `NARSOR_ENROLLMENT_CODE` or
//! `--enrollment-code-file` (R12).
//!
//! Every flag can also come from the environment (`NARSOR_…`, see `--help`),
//! which is how the Deployment in `deploy/kubernetes/` configures it.
//!
//! # Identity
//!
//! The controller's identity is the `nsk.…` credential in
//! `--credential-file`: its id and an Ed25519 key it generated itself
//! ([`narsor_controller_client::pop`]). On the first start the file does not exist yet;
//! the controller then redeems the one-time enrollment code, binding a
//! freshly generated key, and persists the credential `0600`. Every later
//! start loads it and ignores a code still lying around in the environment,
//! so a restarted Pod does not try to re-enroll with a spent code.
//!
//! # Cluster access
//!
//! In-cluster by default (service-account token and CA bundle, the Pod's
//! namespace); `--api-server` with `--token-file`/`--ca-file` reaches a
//! cluster from outside, without any kubeconfig parsing.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::Args;

use crate::kubernetes::client::{ClusterAccess, TokenSource};
use crate::kubernetes::{KubernetesBackend, KubernetesBackendConfig, OwnerPod};
use crate::ssh_host_keys::SshHostKeys;
use narsor_controller_client::controller_runtime::load_or_enroll as load_controller_identity;
use narsor_controller_client::ControllerClient;
use narsor_controller_runtime::{
    Controller, ControllerConfig, EnrollmentError, ENROLLMENT_CODE_ENV,
};

const EXIT_SUCCESS: i32 = 0;
const EXIT_FAILURE: i32 = 1;
const EXIT_USAGE: i32 = 2;

/// How a controller reaches the control plane, whichever backend it drives.
///
/// The values are optional here and checked after parsing
/// ([`Self::resolve`]), so a missing one is reported with the environment
/// variable that can give it too.
#[derive(Debug, Clone, Default, Args)]
pub struct ConnectionArgs {
    /// The control plane's base URL, as the controller reaches it.
    #[arg(long, env = "NARSOR_CONTROL_PLANE", value_name = "URL")]
    pub control_plane: Option<String>,

    /// The control plane's base URL as runners reach it from their
    /// workloads; defaults to `--control-plane`.
    #[arg(long, env = "NARSOR_RUNNER_CONTROL_PLANE", value_name = "URL")]
    pub runner_control_plane: Option<String>,

    /// File holding the one-time enrollment code, redeemed when the
    /// credential file does not exist yet. The code can also come from
    /// NARSOR_ENROLLMENT_CODE; it is never accepted on the command line.
    #[arg(long, env = "NARSOR_ENROLLMENT_CODE_FILE", value_name = "FILE")]
    pub enrollment_code_file: Option<PathBuf>,

    /// Refused: only here to explain where the code goes instead.
    #[arg(long, hide = true, value_name = "CODE")]
    pub enrollment_code: Option<String>,

    /// Validity of the backend lease, in seconds.
    #[arg(long, default_value_t = 60, value_name = "SECONDS")]
    pub lease_ttl_secs: u64,
}

/// [`ConnectionArgs`] once every required value is there.
#[derive(Clone)]
pub struct Connection {
    /// The control plane's base URL, as the controller reaches it.
    pub control_plane: String,
    /// The control plane's base URL as runners reach it.
    pub runner_control_plane: String,
    /// Where the controller credential is kept.
    pub credential_file: PathBuf,
    /// The one-time enrollment code, when one was given.
    pub enrollment_code: Option<String>,
    /// Validity of the backend lease.
    pub lease_ttl: Duration,
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The enrollment code is a secret: never in a log line.
        f.debug_struct("Connection")
            .field("control_plane", &self.control_plane)
            .field("runner_control_plane", &self.runner_control_plane)
            .field("credential_file", &self.credential_file)
            .field(
                "enrollment_code",
                &self.enrollment_code.as_ref().map(|_| "<redacted>"),
            )
            .field("lease_ttl", &self.lease_ttl)
            .finish()
    }
}

impl ConnectionArgs {
    /// The connection keeping its credential in `credential_file`, the
    /// enrollment code read from `--enrollment-code-file` or
    /// [`ENROLLMENT_CODE_ENV`] (removed from the environment once read), or
    /// a usage error naming what is missing (`None`: `--credential-file`,
    /// which `kubernetes` takes).
    pub fn resolve(&self, credential_file: Option<PathBuf>) -> Result<Connection, ControllerError> {
        if self.enrollment_code.is_some() {
            // The value is not repeated: it is the secret being protected.
            return Err(ControllerError::usage(format!(
                "--enrollment-code is not accepted: the command line of a process is visible \
                 to every user of the machine. Set {ENROLLMENT_CODE_ENV} or use \
                 --enrollment-code-file"
            )));
        }
        let control_plane = self
            .control_plane
            .clone()
            .ok_or_else(|| missing_argument("--control-plane <URL>", "NARSOR_CONTROL_PLANE"))?;
        let credential_file = credential_file.ok_or_else(|| {
            missing_argument(
                "--credential-file <FILE>",
                "NARSOR_CONTROLLER_CREDENTIAL_FILE",
            )
        })?;
        let enrollment_code = match &self.enrollment_code_file {
            Some(path) => Some(read_enrollment_code(path)?),
            None => {
                let code = std::env::var(ENROLLMENT_CODE_ENV)
                    .ok()
                    .filter(|code| !code.is_empty());
                // Read once, at start, before any child (a runner, the
                // Docker CLI) is spawned: none of them inherits the code.
                std::env::remove_var(ENROLLMENT_CODE_ENV);
                code
            }
        };
        Ok(Connection {
            runner_control_plane: self
                .runner_control_plane
                .clone()
                .unwrap_or_else(|| control_plane.clone()),
            control_plane,
            credential_file,
            enrollment_code,
            lease_ttl: Duration::from_secs(self.lease_ttl_secs.max(1)),
        })
    }
}

/// A usage error for a required argument given neither as a flag nor in
/// the environment.
pub(crate) fn missing_argument(flag: &str, variable: &str) -> ControllerError {
    ControllerError::usage(format!(
        "error: the following required argument was not provided: {flag} (or {variable})"
    ))
}

fn read_enrollment_code(path: &Path) -> Result<String, ControllerError> {
    let text = fs::read_to_string(path).map_err(|error| {
        ControllerError::usage(format!("cannot read {}: {error}", path.display()))
    })?;
    let code = text.trim_end_matches(['\n', '\r']);
    if code.is_empty() {
        return Err(ControllerError::usage(format!(
            "{} holds no enrollment code",
            path.display()
        )));
    }
    Ok(code.to_string())
}

/// Arguments of `narsor-controller kubernetes`.
#[derive(Debug, Clone, Args)]
pub struct KubernetesArgs {
    /// How the control plane is reached.
    #[command(flatten)]
    pub connection: ConnectionArgs,

    /// Where the controller credential is kept (written on enrollment).
    #[arg(long, env = "NARSOR_CONTROLLER_CREDENTIAL_FILE", value_name = "FILE")]
    pub credential_file: Option<PathBuf>,

    /// The Kubernetes backend configuration (YAML).
    #[arg(long, env = "NARSOR_KUBERNETES_CONFIG", value_name = "FILE")]
    pub kubernetes_config: Option<PathBuf>,

    /// The Narsor runtime bundle every task Pod materializes, by digest;
    /// overrides `runtime_bundle` of the backend configuration (KTD6).
    #[arg(long, env = "NARSOR_RUNTIME_BUNDLE", value_name = "IMAGE")]
    pub runtime_bundle: Option<String>,

    /// The `egress-init` image of the task Pods, by digest. A task Pod with
    /// the egress filter is refused without it.
    #[arg(long, env = "NARSOR_EGRESS_INIT_IMAGE", value_name = "IMAGE")]
    pub egress_init_image: Option<String>,

    /// The `egress-filter` image of the task Pods, by digest. A task Pod
    /// with the egress filter is refused without it.
    #[arg(long, env = "NARSOR_EGRESS_FILTER_IMAGE", value_name = "IMAGE")]
    pub egress_filter_image: Option<String>,

    /// The name of the Pod this controller runs in. With it and
    /// `--pod-uid` the controller runs the automation worker, in a Pod
    /// that Kubernetes removes together with this one.
    #[arg(
        long,
        env = "NARSOR_POD_NAME",
        value_name = "NAME",
        requires = "pod_uid"
    )]
    pub pod_name: Option<String>,

    /// The UID of the Pod this controller runs in.
    #[arg(
        long,
        env = "NARSOR_POD_UID",
        value_name = "UID",
        requires = "pod_name"
    )]
    pub pod_uid: Option<String>,

    /// How the cluster is reached.
    #[command(flatten)]
    pub cluster: ClusterArgs,
}

/// The helper commands of `narsor-controller kubernetes`, which take none
/// of the controller's arguments. An operator runs them in the controller
/// Pod (`kubectl exec`).
#[derive(Debug, Clone, clap::Subcommand)]
pub enum KubernetesCommand {
    /// Forgets an SSH host key the controller recorded for its tasks.
    SshHostKey {
        /// What to do with the recorded keys.
        #[command(subcommand)]
        command: KubernetesSshHostKeyCommand,
    },
}

/// What `narsor-controller kubernetes ssh-host-key` can do.
#[derive(Debug, Clone, clap::Subcommand)]
pub enum KubernetesSshHostKeyCommand {
    /// Forgets every recorded key of HOST, so the next launch records the
    /// key the host has now.
    Forget(KubernetesForgetArgs),
}

/// Arguments of `narsor-controller kubernetes ssh-host-key forget`.
#[derive(Debug, Clone, Args)]
pub struct KubernetesForgetArgs {
    /// The host: `host`, or `[host]:port` for another port than 22.
    #[arg(value_name = "HOST")]
    pub host: String,

    /// The controller credential file; the recorded keys are in
    /// `ssh/known_hosts` beside it.
    #[arg(long, env = "NARSOR_CONTROLLER_CREDENTIAL_FILE", value_name = "FILE")]
    pub credential_file: Option<PathBuf>,
}

/// The command a person runs in the controller Pod, followed by a host, to
/// forget a recorded SSH host key.
pub const KUBERNETES_FORGET_COMMAND: &str = "narsor-controller kubernetes ssh-host-key forget";

/// Where a Kubernetes controller records the SSH host keys of its tasks'
/// repository hosts: `ssh/known_hosts` beside its credential, on the
/// controller's state volume, so they survive a restart.
pub fn kubernetes_known_hosts_file(credential_file: &Path) -> PathBuf {
    credential_file
        .parent()
        .unwrap_or(Path::new("."))
        .join("ssh")
        .join("known_hosts")
}

/// Runs a helper command of `narsor-controller kubernetes`.
pub fn kubernetes_helper_command(command: KubernetesCommand) -> i32 {
    exit_code(match command {
        KubernetesCommand::SshHostKey {
            command: KubernetesSshHostKeyCommand::Forget(args),
        } => args
            .credential_file
            .ok_or_else(|| {
                missing_argument(
                    "--credential-file <FILE>",
                    "NARSOR_CONTROLLER_CREDENTIAL_FILE",
                )
            })
            .and_then(|credential| {
                crate::local::forget_ssh_host_key(
                    &kubernetes_known_hosts_file(&credential),
                    &args.host,
                )
            }),
    })
}

/// How a `narsor-controller` command reaches the cluster.
#[derive(Debug, Clone, Args)]
pub struct ClusterArgs {
    /// Namespace of the task objects; overrides the configuration and the
    /// in-cluster default.
    #[arg(long, env = "NARSOR_KUBERNETES_NAMESPACE", value_name = "NAMESPACE")]
    pub namespace: Option<String>,

    /// API server URL, to run outside the cluster.
    #[arg(long, env = "NARSOR_KUBERNETES_API_SERVER", value_name = "URL")]
    pub api_server: Option<String>,

    /// Bearer token file for `--api-server` (re-read on every request).
    #[arg(long, env = "NARSOR_KUBERNETES_TOKEN_FILE", value_name = "FILE")]
    pub token_file: Option<PathBuf>,

    /// CA bundle (PEM) for `--api-server`.
    #[arg(long, env = "NARSOR_KUBERNETES_CA_FILE", value_name = "FILE")]
    pub ca_file: Option<PathBuf>,
}

/// A failure of the controller command, with its exit code.
#[derive(Debug)]
pub struct ControllerError {
    /// What went wrong.
    pub message: String,
    /// The exit code.
    pub code: i32,
}

impl ControllerError {
    pub(crate) fn usage(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: EXIT_USAGE,
        }
    }

    pub(crate) fn failure(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: EXIT_FAILURE,
        }
    }
}

/// Runs `narsor-controller kubernetes`: the controller until `SIGTERM` or
/// Ctrl-C.
pub async fn kubernetes_command(args: KubernetesArgs) -> i32 {
    exit_code(run_kubernetes(args).await)
}

/// The exit code of a command's outcome, its failure printed.
pub(crate) fn exit_code(outcome: Result<(), ControllerError>) -> i32 {
    match outcome {
        Ok(()) => EXIT_SUCCESS,
        Err(error) => {
            eprintln!("{}", error.message);
            error.code
        }
    }
}

async fn run_kubernetes(args: KubernetesArgs) -> Result<(), ControllerError> {
    let connection = args.connection.resolve(args.credential_file.clone())?;
    let kubernetes_config = args.kubernetes_config.clone().ok_or_else(|| {
        missing_argument("--kubernetes-config <FILE>", "NARSOR_KUBERNETES_CONFIG")
    })?;
    let mut config = read_backend_config(&kubernetes_config)?;
    if args.cluster.namespace.is_some() {
        config.namespace = args.cluster.namespace.clone();
    }
    if let Some(bundle) = args
        .runtime_bundle
        .clone()
        .filter(|bundle| !bundle.is_empty())
    {
        config.runtime_bundle = Some(bundle);
    }
    config.egress_init_image = args
        .egress_init_image
        .clone()
        .filter(|image| !image.is_empty());
    config.egress_filter_image = args
        .egress_filter_image
        .clone()
        .filter(|image| !image.is_empty());
    let access = cluster_access(&args.cluster, config.namespace.clone())?;
    let mut backend = KubernetesBackend::new(&access, config)
        .map_err(ControllerError::usage)?
        .with_ssh_host_keys(SshHostKeys::new(
            kubernetes_known_hosts_file(&connection.credential_file),
            KUBERNETES_FORGET_COMMAND,
        ));
    if let (Some(name), Some(uid)) = (args.pod_name, args.pod_uid) {
        backend = backend.with_own_pod(OwnerPod { name, uid });
    }

    let client = load_or_enroll(
        &connection.control_plane,
        &connection.credential_file,
        connection.enrollment_code.as_deref(),
    )
    .await?;
    let mut controller_config = ControllerConfig::new(connection.runner_control_plane);
    controller_config.lease_ttl = connection.lease_ttl;
    tracing::info!(namespace = %backend.namespace(), "controller: driving the Kubernetes backend");
    Controller::new(backend, client, controller_config)
        .run(shutdown_signal())
        .await;
    Ok(())
}

/// Reads and parses the backend configuration file. Its rules are not
/// checked, except that `automation_worker_log` is a valid log filter: the
/// cluster's admission policy enforces the others, and
/// `narsor_shared::kubernetes_backend::config_problems` reports them.
pub fn read_backend_config(path: &Path) -> Result<KubernetesBackendConfig, ControllerError> {
    let text = fs::read_to_string(path).map_err(|error| {
        ControllerError::usage(format!("cannot read {}: {error}", path.display()))
    })?;
    parse_backend_config(&text).map_err(|error| {
        ControllerError::usage(format!(
            "{} is not a valid configuration: {error}",
            path.display()
        ))
    })
}

/// Parses the backend configuration text.
pub fn parse_backend_config(text: &str) -> Result<KubernetesBackendConfig, serde_yaml::Error> {
    let config: KubernetesBackendConfig = serde_yaml::from_str(text)?;
    if let Some(filter) = &config.automation_worker_log {
        // An empty filter parses (it shows only errors), and a line break
        // would not survive as an environment value of the Pod's manifest.
        let problem = if filter.trim().is_empty() || filter.contains(['\n', '\r']) {
            Some("it is empty or has a line break".to_string())
        } else {
            tracing_subscriber::EnvFilter::builder()
                .parse(filter)
                .err()
                .map(|error| error.to_string())
        };
        if let Some(problem) = problem {
            return Err(<serde_yaml::Error as serde::de::Error>::custom(format!(
                "automation_worker_log '{filter}' is not a log filter: {problem}"
            )));
        }
    }
    Ok(config)
}

fn cluster_access(
    args: &ClusterArgs,
    namespace: Option<String>,
) -> Result<ClusterAccess, ControllerError> {
    let Some(api_server) = &args.api_server else {
        return ClusterAccess::in_cluster(namespace).map_err(ControllerError::usage);
    };
    let namespace = namespace
        .ok_or_else(|| ControllerError::usage("--api-server needs a namespace (--namespace)"))?;
    let mut access = ClusterAccess::explicit(api_server, namespace);
    if let Some(token) = &args.token_file {
        access.token = TokenSource::File(token.clone());
    }
    if let Some(ca) = &args.ca_file {
        access.ca_pem = Some(fs::read(ca).map_err(|error| {
            ControllerError::usage(format!("cannot read {}: {error}", ca.display()))
        })?);
    }
    Ok(access)
}

/// The controller's identity: the persisted credential when there is one,
/// else a fresh enrollment with `code`, persisted `0600` before first use.
pub async fn load_or_enroll(
    control_plane: &str,
    credential_file: &Path,
    code: Option<&str>,
) -> Result<ControllerClient, ControllerError> {
    load_controller_identity(control_plane, credential_file, code)
        .await
        .map_err(enrollment_error)
}

pub(crate) fn enrollment_error(error: EnrollmentError) -> ControllerError {
    let message = error.message();
    if error.is_usage_error() {
        ControllerError::usage(message)
    } else {
        ControllerError::failure(message)
    }
}

pub(crate) async fn shutdown_signal() {
    use tokio::signal::unix::{signal, SignalKind};

    match signal(SignalKind::terminate()) {
        Ok(mut terminate) => {
            tokio::select! {
                _ = terminate.recv() => {}
                _ = tokio::signal::ctrl_c() => {}
            }
        }
        Err(_) => {
            let _ = tokio::signal::ctrl_c().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_control_plane_is_a_usage_error_naming_the_flag() {
        let error = ConnectionArgs::default()
            .resolve(Some(PathBuf::from("/tmp/credential")))
            .unwrap_err();

        assert_eq!(error.code, EXIT_USAGE);
        assert!(
            error.message.contains("--control-plane"),
            "{}",
            error.message
        );
    }

    #[test]
    fn a_backend_config_naming_a_removed_setting_is_refused_by_name() {
        let error = parse_backend_config("storage_class: narsor-delete\nallowed_secrets: [a/b]\n")
            .unwrap_err();

        assert!(error.to_string().contains("allowed_secrets"), "{error}");
    }

    #[test]
    fn a_backend_config_with_a_bad_worker_log_filter_is_refused_by_name() {
        for filter in ["narsor=nonsense[", "", "info\ndebug"] {
            let text = format!(
                "storage_class: narsor-delete\nautomation_worker_log: {}\n",
                serde_json::to_string(filter).unwrap()
            );

            let error = parse_backend_config(&text).unwrap_err();

            assert!(
                error.to_string().contains("automation_worker_log"),
                "{filter:?}: {error}"
            );
        }
        let config = parse_backend_config(
            "storage_class: narsor-delete\nautomation_worker_log: narsor=debug,info\n",
        )
        .unwrap();
        assert_eq!(
            config.automation_worker_log.as_deref(),
            Some("narsor=debug,info")
        );
    }
}
