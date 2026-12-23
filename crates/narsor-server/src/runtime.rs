//! The daemon process lifecycle (U2).
//!
//! # Control-plane recovery
//!
//! The remote-task control plane (`narsor_engine::orchestration`) keeps its own
//! records; [`recover_orchestration_at_startup`] repairs them before the
//! API — whose control-plane routes this daemon serves — accepts anything.
//! The daemon drives no execution itself: every task runs in a
//! `narsor-runner` under a controller, so there is no execution of its own
//! to reconcile or drain.
//!
//! # The observer worker
//!
//! With `server.observer.enabled: true` the daemon runs
//! `narsor-observer-worker` as its child while no controller runs the
//! worker from the published image of `runtime-automation`
//! ([`crate::observer_worker`]). It starts once the API listens, after the
//! local controller, and stops first at shutdown, while the API still takes
//! its results.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use tokio::signal::unix::{signal, SignalKind};

use crate::api::{ApiHandle, ApiServices, ServerSecurity};
use crate::auth_gate::NetworkAuth;
use crate::catalogue::CatalogueStore;
use crate::local_controller::{controller_program, LocalController, LocalControllerSettings};
use crate::observer_worker::{
    follow_placement, worker_program, ObserverPlan, ObserverWorker, ObserverWorkerSettings,
};
use crate::settings::{LocalControllerPlan, ServerSettings};
use narsor_engine::auth::{OidcVerifier, OwnerStore, SecurityPlan, StartupOwnership};
use narsor_engine::catalogue::{CatalogueHandle, LiveCatalogue};
use narsor_engine::config::{local_controller, Resolved, SettingKey};
use narsor_engine::controller_protocol::{
    AutoResumePass, ProtocolConfig, ProtocolService, SlotReleaseTimings, WorkerPlacement,
};
use narsor_engine::engine::HarnessRegistry;
use narsor_engine::launch::{CatalogLaunchResolver, HarnessDefaults};
use narsor_engine::observers::ObserverStore;
use narsor_engine::orchestration::ControlPlane;
use narsor_engine::persistence::{DaemonInfo, DefaultHarnessSelector};
use narsor_engine::workflows::WorkflowResolver;

use narsor_shared::automation_secrets::AutomationSecretsDir;
use narsor_shared::cli_error::{CliError, Result};

/// How many times a starting daemon tries the instance lock, and the pause
/// between tries: about 20 s, longer than a predecessor's shutdown drain.
const INSTANCE_LOCK_ATTEMPTS: u32 = 40;
const INSTANCE_LOCK_PAUSE: Duration = Duration::from_millis(500);

/// How long the daemon waits for [`crate::api::ApiHandle::wait_drained`]
/// (`axum::serve`'s `with_graceful_shutdown`, its connections-close half) to
/// finish before giving up on it and exiting anyway.
///
/// `axum::serve`'s graceful shutdown waits for every open connection to
/// close on its own — normally near-instant, since an HTTP response ends the
/// connection (or it sits idle only briefly). An SSE stream
/// (`GET /executions/:id/stream`/`GET /events/stream`) is the exception: it
/// is meant to stay open for as long as its client cares to hold it, so if
/// that client's *process* dies without the kernel getting a chance to send
/// a clean TCP close (killed by `SIGKILL`, the machine loses network, ...),
/// the connection can sit half-open from this side indefinitely and
/// `wait_drained` never resolves on its own. No test exercises this specific
/// branch end to end — doing so would need a client that opens an SSE stream
/// and is then killed without a clean close, which none of this crate's
/// current SSE tests do (they all disconnect cleanly); the timeout below is
/// reasoned about, not proven by a failing-then-passing test the way the
/// shutdown-ordering fix a few lines down (`api_handle.stop_accepting()`
/// before the drain, not after) is. Bounding this the same way
/// [`drain_active_runs`] bounds its own wait keeps `SIGTERM`/`daemon stop`
/// reliably responsive regardless of what any given client does; the
/// process exiting closes every remaining connection anyway, and nothing
/// about workflow correctness depends on this finishing cleanly, only on it
/// not hanging forever.
const HTTP_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

/// `narsor daemon` — the foreground entry point: recovery, bind, discovery
/// file, serve until `SIGTERM`, graceful shutdown.
///
/// Runs until it receives `SIGTERM` (from `narsor-server stop`, or any other
/// sender — `kill -TERM <pid>` works too, deliberately, since the discovery
/// file already publishes the PID). Never returns early on its own (R3):
/// the only way out is that signal.
///
/// `settings` is what [`crate::settings::configure`] made of `config`:
/// every rule between the settings already held.
pub async fn run_daemon(config: &Resolved, settings: ServerSettings) -> Result<()> {
    let paths = narsor_engine::persistence::ServerStatePaths::new(config.state_dir());
    // Clients find this daemon only through the rendezvous directory (R7).
    let run = narsor_shared::run_paths::RunPaths::new(config.state_dir());
    let daemon_file = run.daemon_file();
    // One daemon per state directory, held until this function returns. A
    // predecessor that is still shutting down is waited for: two daemons
    // must never drive the same tasks.
    let mut instance_lock = crate::instance_lock::FlockFile::new(paths.daemon_instance_lock_file());
    crate::instance_lock::acquire(
        &mut instance_lock,
        INSTANCE_LOCK_ATTEMPTS,
        INSTANCE_LOCK_PAUSE,
    )
    .await
    .map_err(|error| CliError::failure(error.to_string()))?;
    // Refused before anything starts, not after the controller enrolled.
    run.prepare()
        .map_err(|error| CliError::failure(error.to_string()))?;
    let automation_secrets = prepare_automation_secrets(config)?;
    let ServerSettings {
        security,
        observer,
        owner_defaults,
        bootstrap,
        gateway_secret_file,
        local_controller: local_controller_plan,
    } = settings;
    // Taken out before `server_security` consumes the plan: the public
    // listener publishes it on `GET /auth/v1/client-config`.
    let oidc_client = match &security {
        SecurityPlan::Network(plan) => plan.client.clone(),
        SecurityPlan::Trusted { .. } => None,
    };
    let security = server_security(security, &paths)?;

    let control_plane = recover_orchestration_at_startup(ControlPlane::new(paths.clone()));

    // A harness without a model for a tier is a configuration error found
    // here, not a step that fails hours into a task.
    HarnessRegistry::defaults()
        .check_model_tiers()
        .map_err(CliError::failure)?;
    let supported = HarnessRegistry::defaults()
        .supported()
        .into_iter()
        .map(str::to_owned)
        .collect();
    let selector = Arc::new(
        DefaultHarnessSelector::load(paths.clone(), supported, config.agent_harness().to_string())
            .await
            .map_err(|error| {
                CliError::failure(format!("could not load default harness selection: {error}"))
            })?,
    );
    // Tasks resolve against the same catalogue and start on the same live
    // default harness a local harnessless step would use; their runners
    // follow it afterwards, through the control plane's answers (U7).
    // `server.catalog` counts only until the first approval.
    let unapproved = LiveCatalogue::new(
        config.catalog_dir(),
        WorkflowResolver::new(config.catalog_dir()),
    );
    let catalogue = Arc::new(
        CatalogueStore::open(paths.clone(), Arc::new(unapproved)).map_err(|error| {
            CliError::failure(format!("could not open the approved catalogue: {error}"))
        })?,
    );
    let launch = Arc::new(CatalogLaunchResolver::new(
        Arc::clone(&catalogue) as Arc<dyn CatalogueHandle>,
        owner_defaults,
        Arc::clone(&selector) as Arc<dyn HarnessDefaults>,
    ));
    // A stopped task is read by a read-only runner its controller starts
    // (D63): the control plane reads no task storage, local backend or not.
    // The slot-release and usage-wait periods are read here, once: a
    // change of the configuration applies at the next start.
    let protocol = ProtocolConfig {
        slot_release_timings: SlotReleaseTimings::from_config(config),
        ..ProtocolConfig::default()
    };
    let mut service = ProtocolService::with_config(control_plane, launch.clone(), protocol)
        .with_max_concurrent_tasks(config.max_concurrent_tasks())
        .with_automation_worker(ObserverPlan::policy(observer.as_ref()));
    // The tasks an `always` queue creates belong to the installation owner
    // (A4): the trusted mode's local owner, or the network owner claimed or
    // configured, read at each use.
    if let ServerSecurity::Network { auth, .. } = &security {
        let auth = Arc::clone(auth);
        service = service
            .with_installation_owner(Arc::new(move || auth.owners().installation_owner_ref()));
    }
    let control = Arc::new(service);
    // Before the API serves: the backend's controller may already be
    // trying to enroll with the code.
    let bootstrap_report = bootstrap
        .as_ref()
        .map(|plan| crate::bootstrap::register(&control, plan));
    let _scheduler = spawn_periodic_admission(Arc::clone(&control));
    // The shared catalog sets: a loop of its own, since a fetch can take
    // minutes (KTD9).
    let catalog_sets = catalog_sets(config, &paths, &automation_secrets);
    let _catalog_sets_loop = crate::catalog_sets::spawn_loop(Arc::clone(&catalog_sets));
    // The platform admin's status route and the gateway's sleep status, on
    // the internal listener only.
    let gateway_secret = Arc::new(crate::gateway_secret::GatewaySecret::new(
        gateway_secret_file,
    ));
    let observers_enabled = observer.is_some();
    let internal_routes = match &security {
        ServerSecurity::Network { auth, .. } => Some(
            crate::internal_status::routes(
                crate::internal_status::InternalStatusState {
                    control: Arc::clone(&control),
                    auth: Arc::clone(auth),
                    bootstrap: bootstrap_report,
                },
                Arc::clone(&gateway_secret),
            )
            .merge(crate::internal_status::sleep_status_routes(
                Arc::clone(&control),
                Arc::clone(auth),
                gateway_secret,
                observers_enabled,
                Some(Arc::clone(&catalog_sets)),
            )),
        ),
        ServerSecurity::Trusted { .. } => None,
    };

    let api_handle = crate::api::serve(
        config.catalog_dir().to_path_buf(),
        ApiServices {
            harness_selector: Some(selector),
            control: Some(Arc::clone(&control)),
            local_launch: Some(launch),
            catalogue: Some(catalogue),
            catalog_sets: Some(catalog_sets),
            internal_routes,
            oidc_client,
            local_controller_listener: local_controller_plan
                .as_ref()
                .is_some_and(|plan| plan.network_server),
            ..ApiServices::default()
        },
        security,
    )
    .await
    .map_err(|error| {
        CliError::failure(format!("could not start the daemon's API server: {error}"))
    })?;

    let info = DaemonInfo {
        pid: std::process::id(),
        addr: api_handle.addr(),
        token: api_handle.token().to_string(),
        started_at: Utc::now(),
    };
    // The listener must be ready before the controller enrolls: both the
    // controller and the runner it later starts reach the same local control
    // plane URL.  Do not make the daemon discoverable until the controller
    // holds a lease of its own: otherwise a freshly connected local client
    // can create work in the gap before any controller can take it (R7).
    let local_controller = if let Some(plan) = local_controller_plan {
        if plan.process_mode {
            tracing::warn!(
                "daemon: the local controller runs tasks in the process work mode ({}: true): \
                 a task {}",
                SettingKey::LocalInsecureProcessMode,
                local_controller::PROCESS_MODE_RISK
            );
        }
        let settings = local_controller_settings(config, &plan, &api_handle, &automation_secrets)?;
        Some(
            LocalController::start(settings, Arc::clone(&control))
                .await
                .map_err(CliError::failure)?,
        )
    } else {
        tracing::info!(
            "daemon: server.controller is 'external'; tasks wait as controller offline until a controller enrolls"
        );
        None
    };
    let observer_worker = match observer
        .map(|plan| server_worker(plan, config, &api_handle, &control, &automation_secrets))
        .transpose()
    {
        Ok(worker) => worker.flatten(),
        Err(error) => {
            if let Some(local_controller) = local_controller {
                local_controller.stop().await;
            }
            return Err(error);
        }
    };
    if let Err(error) = info.write(&daemon_file) {
        if let Some(observer_worker) = observer_worker {
            observer_worker.stop().await;
        }
        if let Some(local_controller) = local_controller {
            local_controller.stop().await;
        }
        return Err(CliError::failure(format!(
            "could not write the daemon discovery file: {error}"
        )));
    }
    tracing::info!(
        pid = info.pid,
        addr = %info.addr,
        internal_addr = ?api_handle.internal_addr(),
        "daemon: started and discoverable"
    );

    let mut terminate = signal(SignalKind::terminate()).map_err(|error| {
        CliError::failure(format!("could not install the SIGTERM handler: {error}"))
    })?;
    wait_for_sigterm_keeping_discovery(&mut terminate, &daemon_file, &info).await;

    // A worker's claim held open (a remote worker's too) answers "nothing"
    // now, so the drain below does not wait for its limit (U6).
    control.release_observer_claims();

    // The worker first, while the API still takes the result of a run in
    // progress; one it cannot report is lost at its deadline.
    if let Some(observer_worker) = observer_worker {
        observer_worker.stop().await;
    }

    // Stop the local controller while the API still accepts its signed
    // lease release (R8). A successor can then acquire the lease
    // immediately rather than waiting for expiry.
    if let Some(local_controller) = local_controller {
        local_controller.stop().await;
    }

    // An in-flight request still completes normally (`stop_accepting` only
    // refuses *new* connections).
    api_handle.stop_accepting();

    if tokio::time::timeout(HTTP_SHUTDOWN_TIMEOUT, api_handle.wait_drained())
        .await
        .is_err()
    {
        tracing::warn!(
            "daemon: the HTTP server did not finish draining its connections within the \
             shutdown timeout (likely a client that died without closing an SSE stream \
             cleanly); exiting anyway"
        );
    }
    cleanup_discovery_file(&daemon_file);

    Ok(())
}

/// The directory with the automations' secrets, for the server's own worker,
/// its local controller and the fetch of catalog sets. The default one is
/// created here, before any of them starts: the worker refuses a missing
/// directory. A configured one is the owner's to create.
pub fn prepare_automation_secrets(config: &Resolved) -> Result<AutomationSecretsDir> {
    let secrets = AutomationSecretsDir::new(config.state_dir(), config.secrets_dir());
    secrets
        .prepare_default()
        .map_err(|error| CliError::failure(format!("the automations' secrets: {error}")))?;
    Ok(secrets)
}

/// What the daemon hands its local controller (KTD3): the state and work
/// roots, the launch settings it resolved and the defaults of its `plan`.
/// The controller derives its own directories below the roots (KTD7).
fn local_controller_settings(
    config: &Resolved,
    plan: &LocalControllerPlan,
    api: &ApiHandle,
    automation_secrets: &AutomationSecretsDir,
) -> Result<LocalControllerSettings> {
    let program = controller_program().map_err(CliError::failure)?;
    let mut config_args = local_controller::config_args(config.file().path());
    config_args.extend(local_controller::default_args(
        plan.network_server,
        &config.list(SettingKey::LocalWorkspaceRoots),
        config.catalog_dir(),
        automation_secrets.dir(),
    ));
    Ok(LocalControllerSettings {
        program,
        control_plane: local_controller_url(api.addr(), api.local_controller_addr()),
        state_root: config.state_dir().to_path_buf(),
        work_root: config.work_dir().to_path_buf(),
        // The controller reads its own section (R21) from the file this
        // daemon read, on every start: a restart reads the file again.
        config_args,
        forwarded_env_prefixes: local_controller::forwarded_prefixes(),
        log_directive: config.log_directive(),
    })
}

/// The control plane URL of the local controller: its own loopback
/// listener when there is one, else the API's (loopback) address.
fn local_controller_url(public: SocketAddr, own: Option<SocketAddr>) -> String {
    format!("http://{}", own.unwrap_or(public))
}

/// The URL the observer worker reaches the API at: the configured one, else
/// the internal listener, else the public listener (only a trusted server
/// gets that far, see [`crate::observer_worker::observer_plan`]). An
/// unspecified address (`0.0.0.0`, `::`) is reached at the loopback address
/// of its family, on the same port.
fn worker_url(
    configured: Option<String>,
    public: SocketAddr,
    internal: Option<SocketAddr>,
) -> String {
    if let Some(url) = configured {
        return url;
    }
    let mut addr = internal.unwrap_or(public);
    if addr.ip().is_unspecified() {
        addr.set_ip(match addr.ip() {
            IpAddr::V4(_) => IpAddr::V4(Ipv4Addr::LOCALHOST),
            IpAddr::V6(_) => IpAddr::V6(Ipv6Addr::LOCALHOST),
        });
    }
    format!("http://{addr}")
}

/// How often the daemon looks who must run the observer worker.
const PLACEMENT_INTERVAL: Duration = Duration::from_secs(2);

/// The daemon's own observer worker, running whenever no controller runs
/// one ([`follow_placement`]).
struct ServerWorker {
    stop: tokio::sync::oneshot::Sender<()>,
    following: tokio::task::JoinHandle<()>,
}

impl ServerWorker {
    async fn stop(self) {
        let _ = self.stop.send(());
        if let Err(error) = self.following.await {
            tracing::warn!(%error, "daemon: could not wait for the observer worker to stop");
        }
    }
}

/// Follows the placement of the observer worker `plan` asks for; `None`
/// when the server never runs it itself.
fn server_worker(
    plan: ObserverPlan,
    config: &Resolved,
    api: &ApiHandle,
    control: &Arc<ProtocolService>,
    automation_secrets: &AutomationSecretsDir,
) -> Result<Option<ServerWorker>> {
    let Ok(isolation) = plan.isolation else {
        return Ok(None);
    };
    if plan.placement == Some(WorkerPlacement::TaskImage) {
        return Ok(None);
    }
    let settings = ObserverWorkerSettings {
        program: worker_program().map_err(CliError::failure)?,
        server: worker_url(plan.server, api.addr(), api.internal_addr()),
        secrets_dir: automation_secrets.dir().to_path_buf(),
        isolation,
        log_directive: config.log_directive(),
        supervision: narsor_controller_runtime::Supervision::default(),
    };
    let wanted = {
        let control = Arc::clone(control);
        move || {
            control
                .server_runs_automation_worker()
                .inspect_err(|error| {
                    tracing::warn!(%error, "daemon: cannot tell who runs the observer worker");
                })
                .ok()
        }
    };
    let start = {
        let control = Arc::clone(control);
        move || {
            let control = Arc::clone(&control);
            ObserverWorker::start(settings.clone(), move || {
                control.issue_observer_worker_key()
            })
        }
    };
    let gone = {
        let control = Arc::clone(control);
        move || control.retire_observer_worker_key()
    };
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let following = tokio::spawn(follow_placement(
        wanted,
        start,
        gone,
        PLACEMENT_INTERVAL,
        async move {
            let _ = stopped.await;
        },
    ));
    Ok(Some(ServerWorker { stop, following }))
}

/// How often the daemon re-evaluates queue admission on its own (U10).
const ADMISSION_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);

/// Re-evaluates admission periodically, beside the event-driven passes.
///
/// Two inputs change without any request announcing it: a controller's
/// lease running out (its capacity is then withheld and waiting tasks say
/// `controller_offline`) and an operator editing a backend's limit in the
/// catalogue. The resume policy resumes tasks whose workload was lost once
/// their attempt is due, task materials whose time to live ran out are
/// swept (U9), and observers whose run is due are flagged, on the same tick. The handle is dropped with the daemon's
/// runtime.
fn spawn_periodic_admission(control: Arc<ProtocolService>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(ADMISSION_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            let control = Arc::clone(&control);
            // File I/O under advisory locks: keep it off the async workers.
            let pass = move || {
                run_periodic_pass(&control);
            };
            if let Err(error) = tokio::task::spawn_blocking(pass).await {
                tracing::warn!(%error, "scheduler: periodic admission pass panicked");
            }
        }
    })
}

/// One tick of the daemon's periodic pass: admission, then the resume
/// policy, then the resume after a usage-limit wait, then the slot-release
/// policy (D62), then task materials whose
/// time to live ran out (U9), the reader leases that ran idle (D63), and the
/// observers' schedule. Returns what the resume policy did.
pub fn run_periodic_pass(control: &ProtocolService) -> AutoResumePass {
    control.reschedule();
    // Asks running tasks to stop while they hold more slots than the limit
    // allows, e.g. after the owner lowered it.
    control.limit_stop_pass();
    let resumed = control.auto_resume_pass();
    control.usage_resume_pass();
    // Stops tasks whose deadline came; the slot itself goes on once the
    // runner reached its safe point, and that report re-runs admission.
    control.slot_release_pass();
    // Ends the leases of read-only runners that ran idle, so the desired
    // state stops asking the controller for them.
    control.reader_lease_pass();
    control.sweep_materials();
    // Flags the observers whose run is due for the worker's claim, and
    // records the runs no worker finished in time as lost.
    control.observer_pass();
    resumed
}

/// The shared catalog sets of the server's catalogue: fetched with git in a
/// HOME of their own under the server's state, with the fetch secrets of
/// `automation_secrets` (read whether the observer worker is on or not,
/// KTD7).
fn catalog_sets(
    config: &Resolved,
    paths: &narsor_engine::persistence::ServerStatePaths,
    automation_secrets: &AutomationSecretsDir,
) -> Arc<crate::catalog_sets::CatalogSets> {
    let status_dir = paths.catalog_sets_dir();
    // The git HOME, the SSH host keys and the SSH key copies live beside the
    // set statuses (on the state volume in Kubernetes, so host keys survive
    // a restart); no name ends in `.json`, so none is read as a status.
    let git = narsor_engine::catalog_sets::SetGitFiles::under(&status_dir);
    let fetcher = narsor_engine::catalog_sets::GitSetFetcher::new(git.clone());
    crate::catalog_sets::CatalogSets::new(
        narsor_engine::catalog_sets::SetSync::new(
            config.catalog_dir(),
            Arc::new(fetcher),
            Some(automation_secrets.dir().to_path_buf()),
            status_dir,
        ),
        git,
    )
}

/// The server's security from its checked `plan` (U7).
///
/// In network mode this also opens the installation's ownership records:
/// with no owner configured or recorded, a fresh one-time claim code is
/// printed to stderr (the daemon's log in a container) and stored `0600`
/// beside them for the operator.
fn server_security(
    plan: SecurityPlan,
    paths: &narsor_engine::persistence::ServerStatePaths,
) -> Result<ServerSecurity> {
    let network = match plan {
        SecurityPlan::Trusted { bind, cors } => return Ok(ServerSecurity::Trusted { bind, cors }),
        SecurityPlan::Network(network) => network,
    };
    let issuer = network.oidc.issuer.clone();
    let verifier = OidcVerifier::new(network.oidc)
        .map_err(|error| CliError::failure(format!("{}: {error}", SettingKey::OidcIssuer)))?;
    let (owners, ownership) =
        OwnerStore::open(paths, &issuer, &network.owner).map_err(|error| {
            CliError::failure(format!(
                "could not open the installation owner record: {error}"
            ))
        })?;
    match ownership {
        StartupOwnership::Owned(owner) => tracing::info!(
            subject = %owner.subject,
            bound_by = ?owner.bound_by,
            "daemon: network mode; the installation has an owner"
        ),
        StartupOwnership::Unclaimed { code, code_file } => {
            eprintln!(
                "narsor: this installation has no owner yet. The first user to claim it with \
                 this one-time code becomes its owner:\n  {}\n(also stored in {}; a restart \
                 issues a new code)",
                code.expose(),
                code_file.display()
            );
            tracing::warn!("daemon: network mode; the installation is unclaimed");
        }
        StartupOwnership::Ruled(mode) => tracing::info!(
            ?mode,
            "daemon: network mode; an owner rule decides the installation owner"
        ),
    }
    Ok(ServerSecurity::Network {
        bind: network.bind,
        internal_bind: network.internal_bind,
        auth: Arc::new(NetworkAuth::new(verifier, owners)),
        proxy: network.proxy,
        cors: network.cors,
    })
}

/// Repairs the control plane's own records (U2) — orphaned temporary files
/// and events a crash kept out of a task's log — before the API serves
/// them, so a stream replay never skips one. It judges no task: a task's runner state changes only through its controller's
/// reconciliation, never because this process restarted. The automation
/// store's orphaned temporary files are removed here too, and stored
/// observers of older versions get their one warning. Best-effort: a
/// failure is logged and the daemon still starts.
pub fn recover_orchestration_at_startup(control: ControlPlane) -> ControlPlane {
    match control.recover() {
        Ok(recovery) => {
            for path in &recovery.removed_temp_files {
                tracing::info!(
                    path = %path.display(),
                    "daemon: removed an interrupted control-plane write"
                );
            }
            for (task_id, sequence) in &recovery.republished_events {
                tracing::info!(
                    task_id = %task_id,
                    sequence,
                    "daemon: republished a control-plane event a crash kept out of the log"
                );
            }
            for (task_id, removed) in &recovery.pruned_event_logs {
                tracing::info!(
                    task_id = %task_id,
                    removed,
                    "daemon: deleted the old events of an archived task"
                );
            }
            for task_id in &recovery.converted_records {
                tracing::info!(
                    task_id = %task_id,
                    "daemon: converted a task record to the current version"
                );
            }
            for task_id in &recovery.archived_moves {
                tracing::info!(
                    task_id = %task_id,
                    "daemon: moved an archived task into the archive folder"
                );
            }
            for task_id in &recovery.written_headers {
                tracing::info!(
                    task_id = %task_id,
                    "daemon: wrote the header of an archived task"
                );
            }
            for task_id in &recovery.adopted_losses {
                tracing::info!(
                    task_id = %task_id,
                    "daemon: adopted a workload loss from before the resume policy"
                );
            }
            // R25: old-spec compatibility — remove when every task created
            // before Phase B is archived or refreshed; see
            // docs/follow-ups/2026-12-12-remove-server-assembled-environment.md
            tracing::info!(
                count = recovery.server_assembled_tasks,
                "daemon: unarchived tasks whose environment the server assembled (refresh or \
                 archive them; at zero the compatibility path can be removed)"
            );
        }
        Err(error) => {
            tracing::warn!(error = %error, "daemon: control-plane recovery failed");
        }
    }
    let observers = ObserverStore::new(control.store().paths().clone());
    match observers.cleanup_orphaned_temp_files() {
        Ok(removed) => {
            for path in &removed {
                tracing::info!(
                    path = %path.display(),
                    "daemon: removed an interrupted observer write"
                );
            }
        }
        Err(error) => {
            tracing::warn!(error = %error, "daemon: observer store recovery failed");
        }
    }
    control
}

/// How often the daemon checks that its discovery file is still there.
const DISCOVERY_WATCH_INTERVAL: Duration = Duration::from_secs(5);

/// What the daemon found at its discovery file.
#[derive(Debug, PartialEq, Eq)]
enum DiscoveryRead {
    /// The file is gone.
    Missing,
    /// The file names this PID.
    Pid(u32),
    /// The file exists but could not be read now. Not a reason to write it.
    Unreadable,
}

impl DiscoveryRead {
    fn from_result(result: narsor_engine::persistence::Result<DaemonInfo>) -> Self {
        use narsor_engine::persistence::PersistenceError;
        match result {
            Ok(info) => Self::Pid(info.pid),
            Err(PersistenceError::Io { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound =>
            {
                Self::Missing
            }
            Err(_) => Self::Unreadable,
        }
    }

    /// `true` when no client can find this daemon: a client removed the
    /// file, or it names another PID. The daemon holds the instance lock,
    /// so it is the only legitimate daemon and writes the record again.
    fn needs_rewrite(&self, own_pid: u32) -> bool {
        match self {
            Self::Missing => true,
            Self::Pid(pid) => *pid != own_pid,
            Self::Unreadable => false,
        }
    }
}

/// Waits for `SIGTERM`. Meanwhile, writes `info` again whenever the
/// discovery file is gone, so a client that removed it by mistake does not
/// leave a running daemon undiscoverable.
async fn wait_for_sigterm_keeping_discovery(
    terminate: &mut tokio::signal::unix::Signal,
    daemon_file: &Path,
    info: &DaemonInfo,
) {
    let mut interval = tokio::time::interval(DISCOVERY_WATCH_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    interval.tick().await;
    loop {
        tokio::select! {
            _ = terminate.recv() => {
                tracing::info!("daemon: received SIGTERM, shutting down");
                return;
            }
            _ = interval.tick() => {
                let read = DiscoveryRead::from_result(DaemonInfo::read(daemon_file));
                if read.needs_rewrite(info.pid) {
                    match info.write(daemon_file) {
                        Ok(()) => tracing::warn!(
                            ?read,
                            "daemon: the discovery file was gone or foreign, wrote it again"
                        ),
                        Err(error) => tracing::warn!(
                            error = %error,
                            "daemon: could not write the discovery file again"
                        ),
                    }
                }
            }
        }
    }
}

fn cleanup_discovery_file(path: &Path) {
    if let Err(error) = std::fs::remove_file(path) {
        if error.kind() != std::io::ErrorKind::NotFound {
            tracing::warn!(
                error = %error,
                path = %path.display(),
                "daemon: could not remove the discovery file on shutdown"
            );
        }
    }
}

#[cfg(test)]
mod discovery_watch_tests {
    use super::*;
    use narsor_engine::persistence::PersistenceError;
    use std::io;
    use std::path::PathBuf;

    fn io_error(kind: io::ErrorKind) -> PersistenceError {
        PersistenceError::Io {
            path: PathBuf::from("daemon.json"),
            source: io::Error::from(kind),
        }
    }

    #[test]
    fn a_missing_file_is_written_again() {
        let read = DiscoveryRead::from_result(Err(io_error(io::ErrorKind::NotFound)));
        assert_eq!(read, DiscoveryRead::Missing);
        assert!(read.needs_rewrite(10));
    }

    #[test]
    fn a_file_with_another_pid_is_written_again() {
        assert!(DiscoveryRead::Pid(11).needs_rewrite(10));
    }

    #[test]
    fn a_file_with_its_own_pid_is_left_alone() {
        assert!(!DiscoveryRead::Pid(10).needs_rewrite(10));
    }

    #[test]
    fn a_read_failure_other_than_not_found_is_left_alone() {
        let read = DiscoveryRead::from_result(Err(io_error(io::ErrorKind::PermissionDenied)));
        assert_eq!(read, DiscoveryRead::Unreadable);
        assert!(!read.needs_rewrite(10));
    }
}

#[cfg(test)]
mod worker_url_tests {
    use super::*;

    #[test]
    fn the_observer_worker_gets_a_reachable_url() {
        let public: SocketAddr = "127.0.0.1:4000".parse().unwrap();
        for (configured, internal, want) in [
            (
                Some("https://narsor.example"),
                Some("0.0.0.0:8081"),
                "https://narsor.example",
            ),
            (None, Some("0.0.0.0:8081"), "http://127.0.0.1:8081"),
            (None, Some("[::]:8081"), "http://[::1]:8081"),
            (None, Some("10.1.2.3:8081"), "http://10.1.2.3:8081"),
            (None, None, "http://127.0.0.1:4000"),
        ] {
            assert_eq!(
                worker_url(
                    configured.map(Into::into),
                    public,
                    internal.map(|a| a.parse().unwrap())
                ),
                want
            );
        }
    }

    #[test]
    fn the_local_controller_reaches_its_own_loopback_listener_when_there_is_one() {
        let public: SocketAddr = "10.1.2.3:8080".parse().unwrap();
        let own: SocketAddr = "127.0.0.1:4100".parse().unwrap();
        assert_eq!(
            local_controller_url(public, Some(own)),
            "http://127.0.0.1:4100"
        );
        let trusted: SocketAddr = "127.0.0.1:4000".parse().unwrap();
        assert_eq!(local_controller_url(trusted, None), "http://127.0.0.1:4000");
    }
}
