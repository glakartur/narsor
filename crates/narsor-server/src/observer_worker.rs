//! The daemon's observer worker: `narsor-observer-worker` as a child
//! process, while no controller runs the worker from the task image
//! ([`ProtocolService::server_runs_automation_worker`]). Which of the two
//! runs it can change while the daemon runs; [`follow_placement`] starts
//! and stops the child with it.
//!
//! # The key
//!
//! Before every start of the child the daemon makes a new random key
//! ([`ProtocolService::issue_observer_worker_key`]) and keeps only its
//! SHA-256 digest, in memory. The child gets the key in
//! [`OBSERVER_WORKER_KEY_ENV`] — never as an argument, which `ps` shows. A
//! new start, or a new daemon, makes every earlier key worthless. Nobody
//! else makes or holds such a key, and it opens the worker routes only:
//! claim a run of any (queue, automation) pair, report its result.
//!
//! # What the child gets
//!
//! `--server` (the configured `server.observer.server_url`, or the daemon's own
//! address), the secrets directory and the script user or the waiver, each
//! as a flag. None of the daemon's `NARSOR_*` variables reach it; the key
//! is the one it gets. `RUST_LOG` follows the daemon's log level; the
//! child's stderr is copied, prefixed, to the daemon's log. With a script
//! user, the child gets exactly [`capabilities::WORKER_CAPABILITIES`] as
//! ambient capabilities, when the daemon holds them; every other child of
//! the daemon gets none ([`crate::capabilities`]).
//!
//! # Supervision
//!
//! Like the local controller's ([`crate::child_process`]): one thread
//! starts every incarnation; a child that ends is started again after a
//! pause, doubled on each further failure up to
//! [`child_process::MAX_RESTART_DELAY`]; the daemon's stop ends the child
//! with `SIGTERM`, then `SIGKILL`. There is no readiness to wait for: a
//! worker that cannot reach the control plane only claims nothing, and
//! `observer list` then warns that no worker claims due runs.

use std::future::Future;
use std::os::unix::process::CommandExt as _;
use std::path::PathBuf;
use std::process::Command;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use narsor_controller_runtime::Supervision;
use narsor_engine::config::settings::PLACEMENT_TASK_IMAGE;
use narsor_engine::config::{Problem, Resolved, SettingKey};
use narsor_engine::controller_protocol::credentials::BearerToken;
use narsor_engine::controller_protocol::wire::OBSERVER_WORKER_KEY_ENV;
#[cfg(doc)]
use narsor_engine::controller_protocol::ProtocolService;
use narsor_engine::controller_protocol::{AutomationWorkerPolicy, WorkerPlacement};

use crate::capabilities;
use crate::child_process::{self, Ended, RestartDelay};

/// The program the worker is, installed next to `narsor-server`.
const WORKER_PROGRAM: &str = "narsor-observer-worker";

/// Prefix of the child's lines in the daemon's log.
const LOG_PREFIX: &str = "narsor-observer-worker:";

/// Everything the daemon resolved for its observer worker.
#[derive(Debug, Clone)]
pub struct ObserverWorkerSettings {
    /// The `narsor-observer-worker` executable.
    pub program: PathBuf,
    /// The API's URL for the worker and its scripts.
    pub server: String,
    /// The secrets directory: one file per secret name, flat; a run gets
    /// only the secrets its automation declares.
    pub secrets_dir: Option<PathBuf>,
    /// How scripts are isolated from the worker.
    pub isolation: ScriptIsolation,
    /// The `tracing` filter of the daemon, handed on as `RUST_LOG`.
    pub log_directive: Option<String>,
    /// The pauses before a restart and the time a stopping child gets.
    pub supervision: Supervision,
}

/// Which user scripts run as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScriptIsolation {
    /// This system user, not the daemon's (`--script-user`).
    User(String),
    /// The daemon's own user: a trial only (`--insecure-same-user`).
    SameUser,
}

/// The observer worker as the configuration asks for it, checked before
/// anything starts; what needs the running API (its address, when no URL
/// is configured) is added at start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObserverPlan {
    /// The configured URL of the API, `None` for the daemon's own address.
    pub server: Option<String>,
    /// The secrets directory, `None` for none.
    pub secrets_dir: Option<PathBuf>,
    /// Who must run the worker, `None` to follow the controller.
    pub placement: Option<WorkerPlacement>,
    /// How the server's own worker isolates scripts, or why the server can
    /// run none.
    pub isolation: Result<ScriptIsolation, String>,
}

impl ObserverPlan {
    /// What the control plane must know of `plan` to place the worker.
    pub fn policy(plan: Option<&Self>) -> AutomationWorkerPolicy {
        AutomationWorkerPolicy {
            enabled: plan.is_some(),
            placement: plan.and_then(|plan| plan.placement),
            server_problem: plan.and_then(|plan| plan.isolation.as_ref().err().cloned()),
        }
    }
}

/// The observer worker the configuration enables (`server.observer.*`),
/// `None` when it enables none, or every reason it could not run.
///
/// `needs_url` is true for a network server without an internal listener:
/// its own address is not one the worker may use, its requests must come
/// through the TLS proxy. With an internal listener the worker uses that
/// one, which has no proxy check.
///
/// The script user and the URL are only for a worker of the server's own.
/// With the task-image placement, or with none set and
/// `controller_runs_worker` (the local controller runs tasks in Docker), a
/// missing one is no reason to refuse
/// the start: it is kept in [`ObserverPlan::isolation`].
pub fn observer_plan(
    config: &Resolved,
    needs_url: bool,
    controller_runs_worker: bool,
) -> Result<Option<ObserverPlan>, Vec<Problem>> {
    let Some(worker) = config.observer_worker() else {
        return Ok(None);
    };
    let enabled = SettingKey::ObserverEnabled.key();
    let script_user = SettingKey::ObserverScriptUser.key();
    let same_user = SettingKey::ObserverInsecureSameUser.key();
    let placement = worker
        .placement
        .as_deref()
        .map(|placement| match placement {
            PLACEMENT_TASK_IMAGE => WorkerPlacement::TaskImage,
            _ => WorkerPlacement::Server,
        });
    if worker.script_user.is_some() && worker.insecure_same_user {
        return Err(vec![Problem::at(
            SettingKey::ObserverInsecureSameUser,
            format!("{script_user} and {same_user}: true contradict each other; set one of them"),
        )]);
    }
    let mut missing = Vec::new();
    let isolation = match worker.script_user {
        Some(user) => ScriptIsolation::User(user),
        None => {
            if !worker.insecure_same_user {
                missing.push(Problem::at(
                    SettingKey::ObserverScriptUser,
                    format!(
                        "{enabled}: true needs {script_user}, the system user scripts run as (or \
                         {same_user}: true, for a trial only)"
                    ),
                ));
            }
            ScriptIsolation::SameUser
        }
    };
    if needs_url && worker.server.is_none() {
        let server_url = SettingKey::ObserverServerUrl.key();
        let internal = SettingKey::ServerInternalBind.key();
        missing.push(Problem::at(
            SettingKey::ObserverServerUrl,
            format!(
                "{enabled}: true in network mode needs {server_url}: the URL clients reach the \
                 API at, through the TLS proxy (or {internal}, whose listener the worker uses)"
            ),
        ));
    }
    let controllers = match placement {
        Some(placement) => placement == WorkerPlacement::TaskImage,
        None => controller_runs_worker,
    };
    let isolation = if missing.is_empty() {
        Ok(isolation)
    } else if controllers {
        let reasons: Vec<String> = missing.iter().map(ToString::to_string).collect();
        Err(reasons.join("; "))
    } else {
        return Err(missing);
    };
    Ok(Some(ObserverPlan {
        server: worker.server,
        secrets_dir: worker.secrets_dir,
        placement,
        isolation,
    }))
}

impl ObserverWorkerSettings {
    /// The child's command line and environment, with `key`. Only the key
    /// is a variable of the child's own; the rest are flags.
    pub fn command(&self, key: &str) -> Command {
        let mut command = Command::new(&self.program);
        command.arg("--server").arg(&self.server);
        if let Some(dir) = &self.secrets_dir {
            command.arg("--secrets-dir").arg(dir);
        }
        match &self.isolation {
            ScriptIsolation::User(user) => command.arg("--script-user").arg(user),
            ScriptIsolation::SameUser => command.arg("--insecure-same-user"),
        };
        child_process::prepare(&mut command, self.log_directive.as_deref(), &[]);
        if matches!(self.isolation, ScriptIsolation::User(_)) {
            // SAFETY: the hook only calls `prctl`. It runs after the hook
            // of `prepare`, which cleared the ambient set.
            unsafe {
                command.pre_exec(capabilities::raise_worker_ambient);
            }
        }
        command.env(OBSERVER_WORKER_KEY_ENV, key);
        command
    }
}

/// The `narsor-observer-worker` next to this executable (KTD9), see
/// [`child_process::sibling_program`].
pub fn worker_program() -> Result<PathBuf, String> {
    child_process::sibling_program(WORKER_PROGRAM)
}

/// The running observer worker, supervised until [`Self::stop`].
#[derive(Debug)]
pub struct ObserverWorker {
    stop: mpsc::Sender<()>,
    thread: std::thread::JoinHandle<()>,
}

impl ObserverWorker {
    /// Starts the supervising thread, which starts the child at once with
    /// a key from `issue_key` — one new key for every start
    /// ([`ProtocolService::issue_observer_worker_key`]). Without a key the
    /// supervision ends: the worker is not the server's to run any more.
    pub fn start(
        settings: ObserverWorkerSettings,
        issue_key: impl Fn() -> Option<BearerToken> + Send + 'static,
    ) -> Result<Self, String> {
        let (stop, stopped) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("observer-worker".into())
            .spawn(move || supervise(&settings, &issue_key, &stopped))
            .map_err(|error| format!("cannot start the observer worker's supervisor: {error}"))?;
        tracing::info!("daemon: the observer worker is started");
        Ok(Self { stop, thread })
    }
}

/// A worker [`follow_placement`] starts and stops.
pub trait FollowedWorker {
    /// Whether it ended by itself and is not coming back.
    fn has_ended(&self) -> bool;
    /// Ends it; resolves once it is gone.
    fn stop(self) -> impl Future<Output = ()> + Send;
}

/// Runs a worker of `start` exactly while `wanted` says the server must run
/// one, asking every `interval`, until `shutdown`; the worker is gone when
/// this returns. `gone` is called each time a worker is gone. `None` from `wanted` (it cannot tell) changes nothing.
pub async fn follow_placement<W: FollowedWorker>(
    wanted: impl Fn() -> Option<bool>,
    start: impl Fn() -> Result<W, String>,
    gone: impl Fn(),
    interval: Duration,
    shutdown: impl Future<Output = ()>,
) {
    tokio::pin!(shutdown);
    let mut running: Option<W> = None;
    loop {
        if running.as_ref().is_some_and(FollowedWorker::has_ended) {
            running = None;
            gone();
        }
        match (wanted(), running.take()) {
            (Some(true), None) => match start() {
                Ok(worker) => running = Some(worker),
                Err(error) => {
                    tracing::error!(%error, "daemon: the observer worker could not be started");
                }
            },
            (Some(false), Some(worker)) => {
                tracing::info!(
                    "daemon: the controller runs the automation worker; stopping the server's own"
                );
                worker.stop().await;
                gone();
            }
            (_, unchanged) => running = unchanged,
        }
        tokio::select! {
            () = &mut shutdown => break,
            () = tokio::time::sleep(interval) => {}
        }
    }
    if let Some(worker) = running {
        worker.stop().await;
        gone();
    }
}

impl FollowedWorker for ObserverWorker {
    fn has_ended(&self) -> bool {
        self.thread.is_finished()
    }

    /// Stops the child — `SIGTERM`, a bounded wait, then `SIGKILL` — and
    /// the supervision with it.
    async fn stop(self) {
        let _ = self.stop.send(());
        let thread = self.thread;
        if let Err(error) = tokio::task::spawn_blocking(move || thread.join()).await {
            tracing::warn!(%error, "daemon: could not wait for the observer worker to stop");
        }
    }
}

/// The supervising thread: starts the child with a new key, starts it
/// again when it ends, stops it on request.
fn supervise(
    settings: &ObserverWorkerSettings,
    issue_key: &dyn Fn() -> Option<BearerToken>,
    stopped: &mpsc::Receiver<()>,
) {
    let mut delays = RestartDelay::new(settings.supervision.restart_after);
    loop {
        let started = Instant::now();
        // The key of the incarnation before stops working here.
        let Some(key) = issue_key() else {
            return;
        };
        let outcome = match settings.command(key.expose()).spawn() {
            Ok(mut child) => match child_process::copy_stderr(
                &mut child,
                "observer-worker-log",
                LOG_PREFIX,
                |_| {},
            ) {
                Ok(stderr) => {
                    let outcome = child_process::watch(
                        &mut child,
                        stopped,
                        settings.supervision.stop_timeout,
                        "the observer worker",
                    );
                    let _ = stderr.join();
                    outcome
                }
                Err(error) => Ended::Exited(Err(format!("cannot read its stderr: {error}"))),
            },
            Err(error) => Ended::Exited(Err(format!(
                "cannot start {}: {error}",
                settings.program.display()
            ))),
        };
        drop(key);
        let reason = match outcome {
            Ended::Stopped => return,
            Ended::Exited(Ok(status)) => format!("narsor-observer-worker exited ({status})"),
            Ended::Exited(Err(reason)) => reason,
        };
        let delay = delays.after(started.elapsed());
        tracing::warn!(
            reason = %reason,
            restart_in_secs = delay.as_secs_f64(),
            "daemon: the observer worker ended; starting it again"
        );
        if child_process::stop_requested_within(stopped, delay) {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::os::unix::fs::PermissionsExt as _;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    use narsor_engine::controller_protocol::credentials::ObserverWorkerKey;

    use super::*;

    /// How long a test waits for something the supervision does.
    const TEST_TIMEOUT: Duration = Duration::from_secs(10);

    fn settings(program: PathBuf) -> ObserverWorkerSettings {
        ObserverWorkerSettings {
            program,
            server: "http://127.0.0.1:4100".to_string(),
            secrets_dir: Some(PathBuf::from("/etc/narsor/observer-secrets")),
            isolation: ScriptIsolation::User("narsor-observer-script".to_string()),
            log_directive: Some("info".to_string()),
            supervision: Supervision {
                restart_after: Duration::from_millis(50),
                stop_timeout: Duration::from_secs(2),
            },
        }
    }

    /// A worker of the test: what happens to it goes to a log.
    struct Logged {
        log: Arc<Mutex<Vec<&'static str>>>,
        ended: Arc<AtomicBool>,
    }

    impl FollowedWorker for Logged {
        fn has_ended(&self) -> bool {
            self.ended.load(Ordering::SeqCst)
        }
        async fn stop(self) {
            self.log.lock().unwrap().push("stop");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_servers_worker_starts_and_stops_with_the_controllers_report() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let ended = Arc::new(AtomicBool::new(false));
        let wanted = Arc::new(Mutex::new(Some(true)));
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let interval = Duration::from_secs(1);
        let following = tokio::spawn(follow_placement(
            {
                let wanted = Arc::clone(&wanted);
                move || *wanted.lock().unwrap()
            },
            {
                let (log, ended) = (Arc::clone(&log), Arc::clone(&ended));
                move || {
                    log.lock().unwrap().push("start");
                    ended.store(false, Ordering::SeqCst);
                    Ok(Logged {
                        log: Arc::clone(&log),
                        ended: Arc::clone(&ended),
                    })
                }
            },
            {
                let log = Arc::clone(&log);
                move || log.lock().unwrap().push("gone")
            },
            interval,
            async {
                let _ = stopped.await;
            },
        ));
        let mut expected = Vec::new();
        let steps: [(&str, Option<bool>, bool, &[&str]); 6] = [
            ("no controller runs it", Some(true), false, &["start"]),
            ("nothing changed", Some(true), false, &[]),
            ("the placement cannot be read", None, false, &[]),
            (
                "a controller took it over",
                Some(false),
                false,
                &["stop", "gone"],
            ),
            ("the controller gave it back", Some(true), false, &["start"]),
            ("it ended by itself", Some(true), true, &["gone", "start"]),
        ];
        for (step, now_wanted, ends, happens) in steps {
            *wanted.lock().unwrap() = now_wanted;
            ended.store(ends, Ordering::SeqCst);
            tokio::time::sleep(interval * 2).await;
            expected.extend_from_slice(happens);
            assert_eq!(*log.lock().unwrap(), expected, "{step}");
        }

        stop.send(()).unwrap();
        following.await.unwrap();
        expected.extend(["stop", "gone"]);
        assert_eq!(*log.lock().unwrap(), expected, "the shutdown ends it");
    }

    #[test]
    fn the_key_is_in_the_environment_and_never_an_argument() {
        let command = settings(PathBuf::from("/opt/narsor/narsor-observer-worker"))
            .command("nsw.server.s3cr3t");

        let args: Vec<&OsStr> = command.get_args().collect();
        assert_eq!(
            args,
            [
                "--server",
                "http://127.0.0.1:4100",
                "--secrets-dir",
                "/etc/narsor/observer-secrets",
                "--script-user",
                "narsor-observer-script",
            ]
        );
        let set: Vec<(&OsStr, Option<&OsStr>)> = command.get_envs().collect();
        assert!(set.contains(&(
            OsStr::new(OBSERVER_WORKER_KEY_ENV),
            Some(OsStr::new("nsw.server.s3cr3t"))
        )));
        assert!(set.contains(&(OsStr::new("RUST_LOG"), Some(OsStr::new("info")))));
        // Nothing else of the daemon's settings goes in as a variable.
        for (name, value) in set {
            if name.to_string_lossy().starts_with("NARSOR_") {
                assert!(
                    name == OBSERVER_WORKER_KEY_ENV || value.is_none(),
                    "{name:?} is handed on"
                );
            }
        }
    }

    #[test]
    fn the_waiver_replaces_the_script_user() {
        let mut settings = settings(PathBuf::from("narsor-observer-worker"));
        settings.isolation = ScriptIsolation::SameUser;
        settings.secrets_dir = None;

        let command = settings.command("key");

        let args: Vec<&OsStr> = command.get_args().collect();
        assert_eq!(
            args,
            ["--server", "http://127.0.0.1:4100", "--insecure-same-user"]
        );
    }

    /// A stand-in for `narsor-observer-worker` that records its key and arguments, then
    /// exits at once.
    fn recording_program(dir: &std::path::Path) -> PathBuf {
        let program = dir.join("fake-narsor-observer-worker");
        std::fs::write(
            &program,
            format!(
                "#!/bin/sh\necho \"${OBSERVER_WORKER_KEY_ENV} $*\" >> {}\n",
                dir.join("starts").display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        program
    }

    #[tokio::test]
    async fn a_worker_that_ends_is_started_again_with_a_new_key() {
        let dir =
            std::env::temp_dir().join(format!("narsor-observer-worker-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let keys = Arc::new(ObserverWorkerKey::default());
        let worker = ObserverWorker::start(settings(recording_program(&dir)), {
            let keys = Arc::clone(&keys);
            move || Some(keys.issue())
        })
        .unwrap();

        let deadline = Instant::now() + TEST_TIMEOUT;
        let starts = loop {
            let starts = std::fs::read_to_string(dir.join("starts")).unwrap_or_default();
            if starts.lines().count() >= 3 || Instant::now() > deadline {
                break starts;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        worker.stop().await;

        let given: Vec<&str> = starts
            .lines()
            .map(|line| line.split_once(' ').unwrap().0)
            .collect();
        assert!(given.len() >= 3, "{starts}");
        for line in starts.lines() {
            assert!(line.contains(" --server "), "{line}");
        }
        assert!(
            given.iter().all(|key| key.starts_with("nsw.server.")),
            "{starts}"
        );
        assert_ne!(given[0], given[1], "each start has its own key");
        // A later start ended every key before the last one.
        for key in &given[..given.len() - 1] {
            assert!(!keys.matches(key));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
