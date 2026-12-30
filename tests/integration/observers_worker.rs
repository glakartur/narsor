//! Integration tests of the observer worker (U6): `narsor-observer-worker`'s
//! claim, script execution and result, against a real
//! `ProtocolService` over a temporary catalogue and state root, without a
//! server.
//!
//! The control plane is reached through the worker's [`WorkerApi`] seam,
//! implemented here on the service itself. Where the process is not the
//! subject the script runner is a fake that records what it was asked to
//! start; where it is (time limit, process group, environment), the tests
//! run real `/bin/sh` scripts with short limits, as `actions_script` does.
//! The test that needs two system users is `#[ignore]`d.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration as StdDuration, Instant};

use chrono::{DateTime, Utc};
use futures::future::BoxFuture;
use narsor::api::ClientError;
use narsor_engine::controller_protocol::error::ProtocolError;
use narsor_engine::controller_protocol::service::MAX_STORED_LOG_BYTES;
use narsor_engine::controller_protocol::{
    ProtocolService, SubmitOperatorCommandRequest, WorkerScope,
};
use narsor_engine::domain::TaskId;
use narsor_engine::observers::{
    queue_entry_id, AutomationKey, AutomationRecord, AutomationState, RunId, RunStatus,
    MAX_SCRIPT_OUTPUT_BYTES,
};
use narsor_engine::orchestration::{Clock, ControlPlane, OperatorCommand, OwnerRef};
use narsor_engine::persistence::ServerStatePaths;
use narsor_observer_worker::worker::{
    check_secrets_dir, current_uid, inheritable_environment, kill_all_processes_of, processes_of,
    Masker, ProcessRunner, ScriptEnd, ScriptExit, ScriptRunner, ScriptSpec, ScriptUser, Worker,
    WorkerApi, WorkerOptions, WorkerStop, MASK, MAX_STDERR_BYTES, MAX_STDOUT_BYTES, SCRIPT_FILE,
};
use narsor_protocol::controller::{
    ObserverClaimRequest, ObserverRunOutcome, ObserverRunReport, ObserverRunResultResponse,
    ObserverWorkerRun, OBSERVER_WORKER_KEY_ENV,
};
use serde_json::json;

use crate::automation_support::{always_queue, automation, on_episodes_queue};
use crate::gate_support::{queued_task, review_gate, running, wait_at};

const SENTINEL: &str = "s3cr3t-SENTINEL-4f1c9a";

/// A clock the test moves by hand, starting at the real time: the worker
/// cuts the script's limit by the run's deadline on the wall clock.
#[derive(Debug)]
struct ManualClock(Mutex<DateTime<Utc>>);

impl Clock for ManualClock {
    fn now(&self) -> DateTime<Utc> {
        *self.0.lock().unwrap()
    }
}

/// A catalogue and state root, a service on it, and a directory for the
/// worker's files.
struct Fixture {
    root: PathBuf,
    service: Arc<ProtocolService>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn owner() -> OwnerRef {
    OwnerRef::new("owner")
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("narsor-obs-worker-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(root.join("state")).unwrap();
        fs::create_dir_all(root.join("work")).unwrap();
        let clock = Arc::new(ManualClock(Mutex::new(Utc::now())));
        let service = Arc::new(ProtocolService::new(
            ControlPlane::with_clock(ServerStatePaths::new(root.join("state")), clock),
            crate::environment_support::seeded_resolver(&root.join("state")),
        ));
        Self { root, service }
    }

    fn state_root(&self) -> PathBuf {
        self.root.join("state")
    }

    /// A flat secrets directory (0700) holding `files`.
    fn secrets_dir(&self, files: &[(&str, &str)]) -> PathBuf {
        let dir = self.root.join("secrets");
        fs::create_dir_all(&dir).unwrap();
        set_mode(&dir, 0o700);
        for (name, value) in files {
            fs::write(dir.join(name), format!("{value}\n")).unwrap();
        }
        dir
    }

    fn options(&self) -> WorkerOptions {
        let mut options = WorkerOptions::new("https://narsor.example.com");
        options.work_dir = self.root.join("work");
        options.path = "/usr/bin:/bin".to_string();
        options.kill_grace = StdDuration::from_millis(300);
        options
    }

    /// The `always` queue `jira-intake` served by the automation
    /// `jira-new`, whose check script is `script` and which declares
    /// `secrets` (`(name, env)`); its first run is due.
    fn observer(&self, script: &str, secrets: &[(&str, &str)]) -> AutomationKey {
        automation(&self.state_root(), "jira-new", script, secrets);
        always_queue(
            &self.state_root(),
            "jira-intake",
            "jira-new",
            "{interval_secs: 300}",
        );
        self.service.observer_pass();
        AutomationKey::new("jira-intake", "jira-new").unwrap()
    }

    /// The `on_episodes` queue `mr-review` served by the automation
    /// `gitlab-mr-label`, whose check script is `script`, and a task waiting
    /// at a gate on that queue in episode `input-1`: the pair's run for the
    /// entry is due.
    fn queue_observer(&self, script: &str) -> (AutomationKey, TaskId) {
        automation(&self.state_root(), "gitlab-mr-label", script, &[]);
        on_episodes_queue(
            &self.state_root(),
            "mr-review",
            &["gitlab-mr-label"],
            "{interval_secs: 300}",
        );
        let task = queued_task(&self.service, "task-1", &owner());
        wait_at(&self.service, &task, "input-1", &review_gate("mr-review"));
        self.service.observer_pass();
        (
            AutomationKey::new("mr-review", "gitlab-mr-label").unwrap(),
            task,
        )
    }

    /// The runtime record of the pair `key`.
    fn record(&self, key: &AutomationKey) -> AutomationRecord {
        self.service
            .observers()
            .load(key)
            .unwrap()
            .expect("the pair's record")
    }

    fn api(&self) -> Arc<ServiceApi> {
        Arc::new(ServiceApi {
            service: Arc::clone(&self.service),
        })
    }

    /// How the run `handled_run` ended, from its pair's record.
    fn status_of(&self, handled_run: &str) -> RunStatus {
        let run_id = RunId::parse(handled_run).unwrap();
        let last_run = self.record(&run_id.key).last_run.expect("a finished run");
        assert_eq!(last_run.sequence, run_id.sequence);
        last_run.status
    }

    /// The error file of the failed run `handled_run`.
    fn failure_of(&self, handled_run: &str) -> narsor_engine::observers::RunFailure {
        let run_id = RunId::parse(handled_run).unwrap();
        self.service
            .observers()
            .list_failures(&run_id.key)
            .unwrap()
            .into_iter()
            .find(|failure| failure.sequence == run_id.sequence)
            .expect("the run's error file")
    }

    /// Every file under the state root, as text.
    fn stored_text(&self) -> String {
        let mut text = String::new();
        collect_text(&self.state_root(), &mut text);
        text
    }
}

fn collect_text(dir: &Path, into: &mut String) {
    for entry in fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_text(&path, into);
        } else if let Ok(bytes) = fs::read(&path) {
            into.push_str(&String::from_utf8_lossy(&bytes));
        }
    }
}

fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

/// The worker's control plane, without HTTP: the service's own claim and
/// result, as the worker routes call them.
struct ServiceApi {
    service: Arc<ProtocolService>,
}

fn client_error(error: ProtocolError) -> ClientError {
    match error {
        ProtocolError::Unauthorized => ClientError::Unauthorized,
        ProtocolError::NotFound => ClientError::NotFound,
        ProtocolError::Conflict { .. } => ClientError::Conflict,
        other => ClientError::Server(other.to_string()),
    }
}

impl WorkerApi for ServiceApi {
    fn claim<'a>(
        &'a self,
        _request: &'a ObserverClaimRequest,
    ) -> BoxFuture<'a, Result<Option<ObserverWorkerRun>, ClientError>> {
        let claimed = self
            .service
            .claim_observer_run()
            .map(|claimed| claimed.map(|claimed| claimed.into_wire()))
            .map_err(client_error);
        Box::pin(async move { claimed })
    }

    fn report<'a>(
        &'a self,
        run_id: &'a str,
        report: &'a ObserverRunReport,
    ) -> BoxFuture<'a, Result<ObserverRunResultResponse, ClientError>> {
        let result = self
            .service
            .finish_observer_run(&RunId::parse(run_id).unwrap(), report.clone())
            .map(|run| ObserverRunResultResponse {
                run_id: run_id.to_string(),
                status: serde_json::to_value(run.status)
                    .unwrap()
                    .as_str()
                    .unwrap()
                    .to_string(),
                error: run.error,
            })
            .map_err(client_error);
        Box::pin(async move { result })
    }

    fn ended<'a>(&'a self, run_id: &'a str) -> BoxFuture<'a, Result<bool, ClientError>> {
        let service = Arc::clone(&self.service);
        let run_id = RunId::parse(run_id).unwrap();
        Box::pin(async move {
            service
                .observer_run_ended_waiting(WorkerScope::Every, run_id)
                .await
                .map_err(client_error)
        })
    }
}

/// A control plane with no run due: it holds each claim for `hold`, as
/// its long-poll does, and counts them.
struct NoRunApi {
    hold: StdDuration,
    claims: AtomicUsize,
}

impl WorkerApi for NoRunApi {
    fn claim<'a>(
        &'a self,
        _request: &'a ObserverClaimRequest,
    ) -> BoxFuture<'a, Result<Option<ObserverWorkerRun>, ClientError>> {
        self.claims.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            tokio::time::sleep(self.hold).await;
            Ok(None)
        })
    }

    fn report<'a>(
        &'a self,
        _run_id: &'a str,
        _report: &'a ObserverRunReport,
    ) -> BoxFuture<'a, Result<ObserverRunResultResponse, ClientError>> {
        Box::pin(async { Err(ClientError::NotFound) })
    }
}

/// A control plane that always has a run due, which it hands only to a
/// worker that lacks nothing, and keeps what the worker says.
struct DueApi {
    /// The script of every run and the secrets its automation declares.
    script: Mutex<(String, Vec<(&'static str, &'static str)>)>,
    claims: Mutex<Vec<ObserverClaimRequest>>,
}

impl DueApi {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            script: Mutex::default(),
            claims: Mutex::default(),
        })
    }

    fn next(&self, script: &str, secrets: &[(&'static str, &'static str)]) {
        *self.script.lock().unwrap() = (script.to_string(), secrets.to_vec());
    }

    fn last_claim(&self) -> ObserverClaimRequest {
        self.claims.lock().unwrap().last().unwrap().clone()
    }
}

impl WorkerApi for DueApi {
    fn claim<'a>(
        &'a self,
        request: &'a ObserverClaimRequest,
    ) -> BoxFuture<'a, Result<Option<ObserverWorkerRun>, ClientError>> {
        self.claims.lock().unwrap().push(request.clone());
        let (script, secrets) = self.script.lock().unwrap().clone();
        let secrets: Vec<_> = secrets
            .iter()
            .map(|(name, env)| json!({ "name": name, "env": env }))
            .collect();
        let run = request.is_ready().then(|| {
            serde_json::from_value(json!({
                "run_id": "intake~jira~1",
                "token": "run-token-1",
                "script": script,
                "input": {},
                "secrets": secrets,
                "timeout_secs": 10,
                "deadline": Utc::now() + chrono::Duration::minutes(5),
            }))
            .unwrap()
        });
        Box::pin(async move { Ok(run) })
    }

    fn report<'a>(
        &'a self,
        run_id: &'a str,
        _report: &'a ObserverRunReport,
    ) -> BoxFuture<'a, Result<ObserverRunResultResponse, ClientError>> {
        let answer = json!({ "run_id": run_id, "status": "succeeded" });
        Box::pin(async move { Ok(serde_json::from_value(answer).unwrap()) })
    }
}

/// [`DueApi`] on a server that cannot say whether a run ended.
struct NoEndedApi {
    due: Arc<DueApi>,
    ended: fn() -> ClientError,
}

impl WorkerApi for NoEndedApi {
    fn claim<'a>(
        &'a self,
        request: &'a ObserverClaimRequest,
    ) -> BoxFuture<'a, Result<Option<ObserverWorkerRun>, ClientError>> {
        self.due.claim(request)
    }

    fn report<'a>(
        &'a self,
        run_id: &'a str,
        report: &'a ObserverRunReport,
    ) -> BoxFuture<'a, Result<ObserverRunResultResponse, ClientError>> {
        self.due.report(run_id, report)
    }

    fn ended<'a>(&'a self, _run_id: &'a str) -> BoxFuture<'a, Result<bool, ClientError>> {
        Box::pin(async { Err((self.ended)()) })
    }
}

/// A control plane that refuses the worker's key.
struct RefusingApi(fn() -> ClientError);

impl WorkerApi for RefusingApi {
    fn claim<'a>(
        &'a self,
        _request: &'a ObserverClaimRequest,
    ) -> BoxFuture<'a, Result<Option<ObserverWorkerRun>, ClientError>> {
        Box::pin(async { Err((self.0)()) })
    }

    fn report<'a>(
        &'a self,
        _run_id: &'a str,
        _report: &'a ObserverRunReport,
    ) -> BoxFuture<'a, Result<ObserverRunResultResponse, ClientError>> {
        Box::pin(async { Err((self.0)()) })
    }
}

type Reply = Box<dyn Fn(&ScriptSpec) -> io::Result<ScriptExit> + Send + Sync>;

/// Starts nothing: records each spec and answers with `reply`.
struct FakeRunner {
    specs: Mutex<Vec<ScriptSpec>>,
    reply: Reply,
}

impl FakeRunner {
    fn new(
        reply: impl Fn(&ScriptSpec) -> io::Result<ScriptExit> + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            specs: Mutex::new(Vec::new()),
            reply: Box::new(reply),
        })
    }

    fn exiting(code: i32, stdout: &str, stderr: &str) -> Arc<Self> {
        let (stdout, stderr) = (stdout.to_string(), stderr.to_string());
        Self::new(move |_| Ok(exit(ScriptEnd::Exited(code), &stdout, &stderr)))
    }

    fn specs(&self) -> Vec<ScriptSpec> {
        self.specs.lock().unwrap().clone()
    }
}

impl ScriptRunner for FakeRunner {
    fn run(&self, spec: ScriptSpec) -> BoxFuture<'_, io::Result<ScriptExit>> {
        // The run directory exists while the script runs, with the script.
        assert!(spec.cwd.join(SCRIPT_FILE).is_file());
        let reply = (self.reply)(&spec);
        self.specs.lock().unwrap().push(spec);
        Box::pin(async move { reply })
    }
}

fn exit(end: ScriptEnd, stdout: &str, stderr: &str) -> ScriptExit {
    ScriptExit {
        end,
        stdout: stdout.as_bytes().to_vec(),
        stdout_total: stdout.len() as u64,
        stderr: stderr.as_bytes().to_vec(),
        stderr_total: stderr.len() as u64,
    }
}

fn env_names(spec: &ScriptSpec) -> Vec<&str> {
    let mut names: Vec<&str> = spec.env.iter().map(|(name, _)| name.as_str()).collect();
    names.sort_unstable();
    names
}

fn env_value<'a>(spec: &'a ScriptSpec, name: &str) -> Option<&'a str> {
    spec.env
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
}

// ---------------------------------------------------------------------------
// What the components of the runtime deliver
// ---------------------------------------------------------------------------

/// Worker options with a HOME of the scripts, `deliver` as component
/// secrets and the files of `secrets_dir`.
fn delivering(fx: &Fixture, secrets_dir: PathBuf, deliver: &[&str]) -> (WorkerOptions, PathBuf) {
    let home = fx.root.join("home");
    fs::create_dir_all(&home).unwrap();
    let mut options = fx.options();
    options.secrets_dir = Some(secrets_dir);
    options.component_secrets = deliver.iter().map(|grant| grant.parse().unwrap()).collect();
    options.inherited_env = vec![("HOME".to_string(), home.display().to_string())];
    (options, home)
}

/// The stdout and stderr of the next run, which must succeed.
async fn output_of(worker: &Worker<Arc<DueApi>, ProcessRunner>) -> (String, String) {
    let report = worker.run_once().await.unwrap().expect("a run").report;
    let done = ObserverRunOutcome::Exited { exit_code: 0 };
    assert_eq!(report.outcome, done, "{}", report.stderr);
    (report.stdout, report.stderr)
}

/// Covers AE1 and AE3: every script gets the secret of the component, one
/// automation can replace it for itself, and no value leaves the worker.
#[tokio::test]
async fn an_automations_own_secret_replaces_the_components_for_that_automation_only() {
    let fx = Fixture::new();
    let secrets = fx.secrets_dir(&[("gitlab-token", "glpat-shared"), ("bot-token", "glpat-bot")]);
    let (options, home) = delivering(&fx, secrets, &["gitlab-token=env:GITLAB_TOKEN"]);
    let api = DueApi::new();
    let worker = Worker::new(Arc::clone(&api), ProcessRunner, options);
    let script = "printf %s \"$GITLAB_TOKEN\" > \"$HOME/seen\"; echo glpat-shared glpat-bot\n";

    for (own, expected) in [
        (&[("bot-token", "GITLAB_TOKEN")][..], "glpat-bot"),
        (&[][..], "glpat-shared"),
    ] {
        api.next(script, own);
        let (stdout, _) = output_of(&worker).await;
        assert_eq!(fs::read_to_string(home.join("seen")).unwrap(), expected);
        assert!(!stdout.contains(expected), "{stdout}");
        if !own.is_empty() {
            assert_eq!(stdout, format!("{MASK} {MASK}\n"));
        }
    }
}

/// A key or a JSON document in a variable: a script can print one line.
#[tokio::test]
async fn one_line_of_a_secret_variable_with_two_lines_is_masked() {
    let fx = Fixture::new();
    let secrets = fx.secrets_dir(&[
        ("shared-key", "first shared line\nsecond shared line"),
        ("own-key", "first own line\nsecond own line"),
    ]);
    let (options, _) = delivering(&fx, secrets, &["shared-key=env:SHARED_KEY"]);
    let api = DueApi::new();
    let worker = Worker::new(Arc::clone(&api), ProcessRunner, options);

    api.next(
        "echo \"$SHARED_KEY\" | tail -n 1; echo \"$OWN_KEY\" | tail -n 1\n",
        &[("own-key", "OWN_KEY")],
    );
    let (stdout, _) = output_of(&worker).await;

    assert_eq!(stdout, format!("{MASK}\n{MASK}\n"));
}

/// Covers R9: whatever one script does to a file in HOME, the next one
/// finds it as published, and nothing outside HOME is written.
#[tokio::test]
async fn a_file_secret_is_whole_again_for_every_script() {
    let fx = Fixture::new();
    let content = "host: gitlab.example.com\ntoken: glpat-one-long-line";
    let secrets = fx.secrets_dir(&[("glab-login", content)]);
    let (options, home) = delivering(
        &fx,
        secrets,
        &["glab-login=file:.config/glab-cli/hosts.yml"],
    );
    let outside = fx.root.join("outside");
    fs::write(&outside, "untouched").unwrap();
    let api = DueApi::new();
    let worker = Worker::new(Arc::clone(&api), ProcessRunner, options);
    let check = "cd \"$HOME/.config/glab-cli\"; cat hosts.yml > \"$HOME/seen\"\n\
                 [ \"$(stat -c %a hosts.yml)\" = 600 ] || exit 4\n\
                 grep token hosts.yml >&2\n";

    for leave in [
        "rm -r ../glab-cli",
        "echo other > hosts.yml",
        "rm hosts.yml; mkdir -p hosts.yml/x",
        &format!("rm hosts.yml; ln -s '{}' hosts.yml", outside.display()),
        &format!(
            "cd \"$HOME\"; rm -r .config; ln -s '{}' .config",
            fx.root.display()
        ),
        "true",
    ] {
        api.next(&format!("set -e\n{check}{leave}\n"), &[]);
        let (_, stderr) = output_of(&worker).await;
        assert_eq!(
            fs::read_to_string(home.join("seen")).unwrap(),
            format!("{content}\n"),
            "before: {leave}"
        );
        assert_eq!(stderr, format!("{MASK}\n"), "one line of the file");
    }
    assert_eq!(fs::read_to_string(&outside).unwrap(), "untouched");
}

/// Covers AE4 and R10: what the worker lacks is said in the claim, never as
/// a failed run, and the next claim after the owner's fix gets the run.
#[tokio::test]
async fn what_is_missing_is_told_in_the_claim_until_the_owner_adds_it() {
    let fx = Fixture::new();
    let source = fx.root.join("mounted");
    fs::create_dir_all(&source).unwrap();
    let (mut options, _) = delivering(
        &fx,
        fx.root.join("private"),
        &["gitlab-token=env:GITLAB_TOKEN", "gitlab-token=file:.token"],
    );
    options.secrets_source = Some(source.clone());
    let api = DueApi::new();
    api.next("[ \"$GITLAB_TOKEN\" = \"$(cat \"$HOME/.token\")\" ]\n", &[]);
    let worker = Worker::new(Arc::clone(&api), ProcessRunner, options);

    assert!(worker.run_once().await.unwrap().is_none());
    let claim = api.last_claim();
    assert_eq!(claim.missing_secrets, ["gitlab-token"]);
    assert_eq!(claim.problem, None);

    fs::write(source.join("gitlab-token"), b"glpat-\0\n").unwrap();
    assert!(worker.run_once().await.unwrap().is_none());
    let claim = api.last_claim();
    assert!(claim.missing_secrets.is_empty());
    let problem = claim.problem.expect("a value no variable can hold");
    assert!(
        problem.contains("'gitlab-token'") && !problem.contains("glpat"),
        "{problem}"
    );

    fs::write(source.join("gitlab-token"), "glpat-1").unwrap();
    output_of(&worker).await;
    assert_eq!(api.last_claim(), ObserverClaimRequest::default());

    // Taken away again, it is gone from the worker too.
    fs::remove_file(source.join("gitlab-token")).unwrap();
    assert!(worker.run_once().await.unwrap().is_none());
    assert_eq!(api.last_claim().missing_secrets, ["gitlab-token"]);
    assert!(!fx.root.join("private/gitlab-token").exists());
    assert!(!fx.root.join("home/.token").exists());
}

/// The mounted directory of the component `name` with only `script`.
fn component_mount(fx: &Fixture, name: &str, script: &str) -> PathBuf {
    let mount = fx.root.join(name);
    fs::create_dir_all(&mount).unwrap();
    let manifest = json!({
        "component": name,
        "script": narsor_catalog::digest::sha256_hex(script.as_bytes()),
    });
    fs::write(mount.join("component.json"), manifest.to_string()).unwrap();
    fs::write(mount.join("start"), script).unwrap();
    mount
}

/// C9: the `start` scripts run once for the worker, before its first run,
/// and not again for each automation script.
#[tokio::test]
async fn the_start_scripts_of_components_run_once_before_the_first_automation_script() {
    let fx = Fixture::new();
    let secrets = fx.secrets_dir(&[]);
    let (mut options, home) = delivering(&fx, secrets, &[]);
    options.component_start = vec![component_mount(
        &fx,
        "agent",
        "echo started >> \"$HOME/log\"\n",
    )];
    let api = DueApi::new();
    let worker = Worker::new(Arc::clone(&api), ProcessRunner, options);

    for _ in 0..2 {
        api.next("echo run >> \"$HOME/log\"\n", &[]);
        output_of(&worker).await;
    }

    let log = fs::read_to_string(home.join("log")).unwrap();
    assert_eq!(log, "started\nrun\nrun\n");
}

/// While a `start` script fails, the claim says why and gets no run. The
/// component and the end of the output are named, but no secret.
#[tokio::test]
async fn a_failed_start_script_holds_the_automation_scripts_back() {
    let fx = Fixture::new();
    let secrets = fx.secrets_dir(&[("gitlab-token", "glpat-shared")]);
    let (mut options, home) = delivering(&fx, secrets, &["gitlab-token=file:.token"]);
    let script = "echo \"no login with $(cat \"$HOME/.token\")\"; exit 3\n";
    options.component_start = vec![component_mount(&fx, "glab", script)];
    let api = DueApi::new();
    api.next("touch \"$HOME/ran\"\n", &[]);
    let worker = Worker::new(Arc::clone(&api), ProcessRunner, options);

    assert!(worker.run_once().await.unwrap().is_none());

    let problem = api.last_claim().problem.expect("the failed script");
    assert!(problem.contains("component 'glab'"), "{problem}");
    assert!(
        problem.contains(&format!("no login with {MASK}")),
        "{problem}"
    );
    assert!(!home.join("ran").exists());
}

// ---------------------------------------------------------------------------
// Limits shared with the control plane
// ---------------------------------------------------------------------------

#[test]
fn the_workers_limits_are_the_control_planes() {
    assert_eq!(MAX_STDOUT_BYTES, MAX_SCRIPT_OUTPUT_BYTES);
    assert_eq!(MAX_STDERR_BYTES, MAX_STORED_LOG_BYTES);
}

// ---------------------------------------------------------------------------
// Happy path, environment, secrets
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_script_reading_its_input_saves_the_state_it_prints() {
    let fx = Fixture::new();
    // Exits 3 unless its stdin is the claim's input document.
    let id = fx.observer(
        "input=$(cat)\n\
         case \"$input\" in *'\"automation\":\"jira-new\"'*) ;; *) exit 3 ;; esac\n\
         printf '{\"state\": {\"cursor\": 5}}'\n",
        &[],
    );
    let worker = Worker::new(fx.api(), ProcessRunner, fx.options());

    let handled = worker.run_once().await.unwrap().expect("a run was due");

    assert_eq!(
        handled.report.outcome,
        ObserverRunOutcome::Exited { exit_code: 0 }
    );
    assert_eq!(handled.accepted.unwrap().status, "succeeded");
    let record = fx.record(&id);
    assert_eq!(record.script_state, Some(json!({"cursor": 5})));
    assert_eq!(fx.status_of(&handled.run_id), RunStatus::Succeeded);
    // The run directory is gone.
    assert_eq!(fs::read_dir(fx.root.join("work")).unwrap().count(), 0);
    // Nothing more is due.
    assert!(worker.run_once().await.unwrap().is_none());
}

#[tokio::test]
async fn an_entry_run_reads_its_gate_in_contract_version_three() {
    // R11: the check phase of the pair, the queue entry with its episode's
    // start and the gate's choices and variables; exit 0 ends the run
    // without an error (R14).
    let fx = Fixture::new();
    let (id, task) = fx.queue_observer("true\n");
    let runner = FakeRunner::exiting(0, "", "");
    let worker = Worker::new(fx.api(), Arc::clone(&runner), fx.options());

    let handled = worker.run_once().await.unwrap().expect("a run was due");

    assert_eq!(fx.status_of(&handled.run_id), RunStatus::Succeeded);
    let input: serde_json::Value = serde_json::from_slice(&runner.specs()[0].stdin).unwrap();
    assert_eq!(input["contract_version"], json!(3));
    assert_eq!(input["phase"], json!("check"));
    assert_eq!(input["queue"], json!("mr-review"));
    assert_eq!(input["automation"], json!("gitlab-mr-label"));
    assert!(input.get("observer").is_none(), "{input}");
    let entry = &input["entry"];
    assert_eq!(entry["task_id"], json!(task.as_str()));
    assert_eq!(entry["episode"], json!("input-1"));
    assert!(entry["episode_started_at"].is_string(), "{entry}");
    assert_eq!(entry["step"], json!("review_work"));
    assert_eq!(entry["params"]["label"], json!("w CR"));
    assert_eq!(
        entry["choices"][1],
        json!({"name": "revise_plan", "description": null, "requires_variables": ["note"]})
    );
    assert_eq!(
        entry["variables"],
        json!([{"name": "note", "type": "text", "description": "What to change"}])
    );
    let record = fx.record(&id);
    assert_eq!(record.state, AutomationState::Active);
}

#[tokio::test]
async fn an_always_run_reads_no_entry() {
    // R25.
    let fx = Fixture::new();
    fx.observer("true\n", &[]);
    let runner = FakeRunner::exiting(0, r#"{"state": {}}"#, "");
    let worker = Worker::new(fx.api(), Arc::clone(&runner), fx.options());

    worker.run_once().await.unwrap().expect("a run was due");

    let input: serde_json::Value = serde_json::from_slice(&runner.specs()[0].stdin).unwrap();
    assert_eq!(input["contract_version"], json!(3));
    assert_eq!(input["queue"], json!("jira-intake"));
    assert!(input.get("entry").is_none(), "{input}");
}

#[tokio::test]
async fn an_entry_run_exiting_two_is_an_error_of_its_entry_only() {
    // R14: the error is recorded for the entry; the pair stays active
    // and counts no failure; the entry stays on its queue.
    let fx = Fixture::new();
    let (id, task) = fx.queue_observer("exit 2\n");
    let worker = Worker::new(fx.api(), ProcessRunner, fx.options());

    let handled = worker.run_once().await.unwrap().expect("a run was due");

    assert_eq!(
        handled.report.outcome,
        ObserverRunOutcome::Exited { exit_code: 2 }
    );
    assert_eq!(fx.status_of(&handled.run_id), RunStatus::Failed);
    let failure = fx.failure_of(&handled.run_id);
    let entry_id = queue_entry_id(&task, "input-1");
    assert_eq!(failure.entry_id.as_deref(), Some(entry_id.as_str()));
    assert_eq!(failure.exit_code, Some(2));
    let record = fx.record(&id);
    assert_eq!(record.state, AutomationState::Active);
    assert_eq!(record.consecutive_failures, 0);
    assert!(fx
        .service
        .observers()
        .queue_entry(&entry_id)
        .unwrap()
        .is_some());
}

#[tokio::test]
async fn the_script_gets_the_explicit_list_and_nothing_else() {
    let fx = Fixture::new();
    let secrets = fx.secrets_dir(&[("jira-token", SENTINEL)]);
    fx.observer("true\n", &[("jira-token", "JIRA_TOKEN")]);
    let runner = FakeRunner::exiting(0, r#"{"state": {}}"#, "");
    let mut options = fx.options();
    options.secrets_dir = Some(secrets);
    let worker = Worker::new(fx.api(), Arc::clone(&runner), options);

    let handled = worker.run_once().await.unwrap().unwrap();

    let specs = runner.specs();
    let spec = &specs[0];
    assert_eq!(
        env_names(spec),
        [
            "HOME",
            "JIRA_TOKEN",
            "NARSOR_OBSERVER_RUN",
            "NARSOR_SERVER",
            "NARSOR_TOKEN",
            "PATH"
        ]
    );
    assert_eq!(env_value(spec, "JIRA_TOKEN"), Some(SENTINEL));
    assert_eq!(
        env_value(spec, "NARSOR_OBSERVER_RUN"),
        Some(handled.run_id.as_str())
    );
    assert!(env_value(spec, "NARSOR_TOKEN").unwrap().starts_with("nso."));
    assert_eq!(
        env_value(spec, "NARSOR_SERVER"),
        Some("https://narsor.example.com")
    );
    assert_eq!(env_value(spec, "HOME"), spec.cwd.to_str());
    assert_eq!(spec.args, [SCRIPT_FILE]);
    let input: serde_json::Value = serde_json::from_slice(&spec.stdin).unwrap();
    assert_eq!(input["automation"], "jira-new");
    assert_eq!(spec.timeout, StdDuration::from_secs(300));
}

#[tokio::test]
async fn a_same_user_script_gets_the_workers_logins_but_never_its_narsor_variables() {
    // `--insecure-same-user`: like a runner's agent, the script sees the
    // user's HOME (glab/gh logins) and PATH; the run's own values win.
    let fx = Fixture::new();
    let secrets = fx.secrets_dir(&[("gitlab-token", SENTINEL)]);
    fx.observer("true\n", &[("gitlab-token", "GITLAB_TOKEN")]);
    let runner = FakeRunner::exiting(0, r#"{"state": {}}"#, "");
    let mut options = fx.options();
    options.secrets_dir = Some(secrets);
    options.inherited_env = inheritable_environment(
        [
            ("HOME", "/home/dev"),
            ("PATH", "/home/dev/.local/bin:/usr/bin"),
            ("GITLAB_TOKEN", "from-the-shell"),
            ("XDG_CONFIG_HOME", "/home/dev/.config"),
            ("NARSOR_OBSERVER_WORKER_KEY", "nsw.key"),
            ("NARSOR_TOKEN", "owner-token"),
        ]
        .map(|(name, value)| (name.to_string(), value.to_string())),
    );
    let worker = Worker::new(fx.api(), Arc::clone(&runner), options);

    worker.run_once().await.unwrap().unwrap();

    let specs = runner.specs();
    let spec = &specs[0];
    assert_eq!(env_value(spec, "HOME"), Some("/home/dev"));
    assert_eq!(
        env_value(spec, "PATH"),
        Some("/usr/bin:/bin:/home/dev/.local/bin:/usr/bin")
    );
    assert_eq!(
        env_value(spec, "XDG_CONFIG_HOME"),
        Some("/home/dev/.config")
    );
    assert_eq!(env_value(spec, "GITLAB_TOKEN"), Some(SENTINEL));
    assert!(env_value(spec, "NARSOR_TOKEN").unwrap().starts_with("nso."));
    assert_eq!(env_value(spec, "NARSOR_OBSERVER_WORKER_KEY"), None);
    let mut names = env_names(spec);
    let count = names.len();
    names.dedup();
    assert_eq!(names.len(), count, "a variable is set twice: {names:?}");
}

#[tokio::test]
async fn the_worker_environment_does_not_reach_a_real_script() {
    // The worker's own variables — a GH_TOKEN among them, in a real
    // deployment — are not passed on: the process starts from an empty
    // environment. Checked against every variable of this test process.
    let fx = Fixture::new();
    fx.observer("env >&2\nprintf '{\"state\": {}}'\n", &[]);
    let worker = Worker::new(fx.api(), ProcessRunner, fx.options());

    let handled = worker.run_once().await.unwrap().unwrap();

    let seen: Vec<&str> = handled
        .report
        .stderr
        .lines()
        .filter_map(|line| line.split_once('=').map(|(name, _)| name))
        .collect();
    let allowed = [
        "PATH",
        "HOME",
        "NARSOR_SERVER",
        "NARSOR_TOKEN",
        "NARSOR_OBSERVER_RUN",
        // Set by the shell itself.
        "PWD",
        "OLDPWD",
        "SHLVL",
        "_",
    ];
    for name in &seen {
        assert!(allowed.contains(name), "the script saw {name}: {seen:?}");
    }
    for (name, _) in std::env::vars() {
        if !allowed.contains(&name.as_str()) {
            assert!(!seen.contains(&name.as_str()), "{name} leaked");
        }
    }
    assert!(handled.report.stderr.contains("PATH=/usr/bin:/bin"));
}

#[tokio::test]
async fn a_declared_secret_is_read_from_the_flat_directory_and_masked() {
    // A4: one installation owner, so `{secrets dir}/{name}`. A file the
    // automation does not declare stays in the directory.
    let fx = Fixture::new();
    let secrets = fx.secrets_dir(&[("gitlab-token", SENTINEL), ("other", "unused-value")]);
    fx.observer(
        "echo \"token $GITLAB_TOKEN\" >&2\nenv >&2\nprintf '{\"state\": {}}'\n",
        &[("gitlab-token", "GITLAB_TOKEN")],
    );
    let mut options = fx.options();
    options.secrets_dir = Some(secrets);
    let worker = Worker::new(fx.api(), ProcessRunner, options);

    let handled = worker.run_once().await.unwrap().unwrap();

    assert_eq!(fx.status_of(&handled.run_id), RunStatus::Succeeded);
    let printed = &handled.report.stderr;
    assert!(printed.contains(&format!("token {MASK}")), "{printed}");
    assert!(
        printed.contains(&format!("GITLAB_TOKEN={MASK}")),
        "{printed}"
    );
    assert!(!printed.contains(SENTINEL), "{printed}");
    assert!(!printed.contains("unused-value"), "{printed}");
}

#[tokio::test]
async fn a_missing_secret_file_fails_the_run_before_the_script_starts() {
    let fx = Fixture::new();
    let secrets = fx.secrets_dir(&[("present", SENTINEL)]);
    let id = fx.observer("true\n", &[("present", "PRESENT"), ("absent", "ABSENT")]);
    let runner = FakeRunner::exiting(0, r#"{"state": {}}"#, "");
    let mut options = fx.options();
    options.secrets_dir = Some(secrets);
    let worker = Worker::new(fx.api(), Arc::clone(&runner), options);

    let handled = worker.run_once().await.unwrap().unwrap();

    assert!(runner.specs().is_empty(), "the script must not start");
    let ObserverRunOutcome::WorkerError { message } = &handled.report.outcome else {
        panic!("{:?}", handled.report.outcome);
    };
    assert!(message.contains("'absent'"), "{message}");
    assert!(!message.contains(SENTINEL), "{message}");
    assert_eq!(fx.status_of(&handled.run_id), RunStatus::WorkerError);
    let record = fx.record(&id);
    assert_eq!(record.script_state, None);
    assert_eq!(record.consecutive_failures, 1);
    assert_eq!(fs::read_dir(fx.root.join("work")).unwrap().count(), 0);
}

#[tokio::test]
async fn a_secret_without_a_secrets_directory_fails_the_run() {
    let fx = Fixture::new();
    fx.observer("true\n", &[("jira-token", "JIRA_TOKEN")]);
    let runner = FakeRunner::exiting(0, r#"{"state": {}}"#, "");
    let worker = Worker::new(fx.api(), Arc::clone(&runner), fx.options());

    let handled = worker.run_once().await.unwrap().unwrap();

    assert!(runner.specs().is_empty());
    assert!(matches!(
        &handled.report.outcome,
        ObserverRunOutcome::WorkerError { message } if message.contains("--secrets-dir")
    ));
}

// ---------------------------------------------------------------------------
// Masking (sentinel)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn secret_values_and_the_token_never_reach_the_server() {
    let fx = Fixture::new();
    let secrets = fx.secrets_dir(&[("jira-token", SENTINEL)]);
    let id = fx.observer(
        "echo \"out $JIRA_TOKEN $NARSOR_TOKEN\"\n\
         printf 'split %s\\001%s\\n' \"$(printf %s \"$JIRA_TOKEN\" | cut -c1-6)\" \"$(printf %s \"$JIRA_TOKEN\" | cut -c7-)\" >&2\n\
         echo \"err $JIRA_TOKEN $NARSOR_TOKEN\" >&2\n\
         exit 1\n",
        &[("jira-token", "JIRA_TOKEN")],
    );
    let mut options = fx.options();
    options.secrets_dir = Some(secrets);
    let worker = Worker::new(fx.api(), ProcessRunner, options);

    let handled = worker.run_once().await.unwrap().unwrap();

    assert_eq!(
        handled.report.outcome,
        ObserverRunOutcome::Exited { exit_code: 1 }
    );
    let run = fx.failure_of(&handled.run_id);
    let stdout = run.stdout.clone().unwrap();
    let stderr = run.stderr.clone().unwrap();
    assert_eq!(stdout, format!("out {MASK} {MASK}\n"));
    assert!(stderr.contains(&format!("err {MASK} {MASK}")), "{stderr}");
    // Cut in two by a control character, it is still masked once the
    // character is gone.
    assert!(stderr.contains(&format!("split {MASK}")), "{stderr}");
    let stored = fx.stored_text();
    assert!(!stored.contains(SENTINEL));
    assert!(!stored.contains(&SENTINEL[..12]));
    // No record keeps a run token; one in the text would be the token
    // leaking through the script's output.
    assert!(!stored.contains("nso."));
    assert_eq!(fx.record(&id).script_state, None);
}

#[tokio::test]
async fn an_error_message_holding_a_secret_is_masked() {
    let fx = Fixture::new();
    let secrets = fx.secrets_dir(&[("jira-token", SENTINEL)]);
    fx.observer("true\n", &[("jira-token", "JIRA_TOKEN")]);
    let runner = FakeRunner::new(|spec| {
        let token = env_value(spec, "NARSOR_TOKEN").unwrap();
        Err(io::Error::other(format!(
            "exec failed near {SENTINEL} and {token}"
        )))
    });
    let mut options = fx.options();
    options.secrets_dir = Some(secrets);
    let worker = Worker::new(fx.api(), Arc::clone(&runner), options);

    let handled = worker.run_once().await.unwrap().unwrap();

    let ObserverRunOutcome::WorkerError { message } = &handled.report.outcome else {
        panic!("{:?}", handled.report.outcome);
    };
    assert_eq!(
        message,
        &format!("cannot start the script: exec failed near {MASK} and {MASK}")
    );
    assert!(!fx.stored_text().contains(SENTINEL));
    assert!(!fx.stored_text().contains("nso."));
}

#[test]
fn the_masker_masks_longest_first_and_strips_control_characters() {
    let masker = Masker::new(["abc", "abcdef", "", "x\u{1}y"]);

    assert_eq!(
        masker.mask("1 abcdef 2 abc 3"),
        format!("1 {MASK} 2 {MASK} 3")
    );
    assert_eq!(masker.mask("ab\u{7}c\u{1b}[31m"), format!("{MASK}[31m"));
    assert_eq!(masker.mask("x\u{1}y and xy"), format!("{MASK} and {MASK}"));
    assert_eq!(masker.mask("line\nnext\ttab"), "line\nnext tab");
    assert_eq!(masker.longest(), 6);
}

#[test]
fn a_token_printed_without_its_line_of_a_secret_file_is_masked() {
    let token = "glpat-4x7Qm2Zk9";
    let addresses = "gitlab.example.com git@gitlab.example.com:team/app.git";
    for content in [
        format!("hosts:\n  gitlab.example.com:\n    token: {token}\n"),
        format!("machine gitlab.example.com login ci password {token}"),
        format!(r#"{{"host":"gitlab.example.com","token":"{token}"}}"#),
        format!("//gitlab.example.com/:_authToken={token}"),
    ] {
        let mut masker = Masker::default();
        masker.add_lines(&content);
        assert_eq!(
            masker.mask(&format!("{token} at {addresses}")),
            format!("{MASK} at {addresses}"),
            "{content}"
        );
    }
}

#[tokio::test]
async fn a_secret_cut_by_the_stderr_limit_is_masked_whole() {
    let fx = Fixture::new();
    let secrets = fx.secrets_dir(&[("jira-token", SENTINEL)]);
    fx.observer("true\n", &[("jira-token", "JIRA_TOKEN")]);
    // The secret starts a few bytes before the limit.
    let runner = FakeRunner::new(|spec| {
        let mut stderr = "e".repeat(MAX_STDERR_BYTES - 4);
        stderr.push_str(SENTINEL);
        stderr.push_str(&"f".repeat(1000));
        let kept = &stderr.as_bytes()[..spec.stderr_limit];
        Ok(ScriptExit {
            end: ScriptEnd::Exited(0),
            stdout: br#"{"state": {}}"#.to_vec(),
            stdout_total: 13,
            stderr: kept.to_vec(),
            stderr_total: stderr.len() as u64,
        })
    });
    let mut options = fx.options();
    options.secrets_dir = Some(secrets);
    let worker = Worker::new(fx.api(), runner, options);

    let handled = worker.run_once().await.unwrap().unwrap();

    let stderr = &handled.report.stderr;
    assert!(stderr.len() <= MAX_STDERR_BYTES);
    assert!(
        stderr.ends_with("[stderr truncated]"),
        "{}",
        &stderr[stderr.len() - 40..]
    );
    assert!(!stderr.contains(&SENTINEL[..4]));
}

// ---------------------------------------------------------------------------
// Limits and process ends
// ---------------------------------------------------------------------------

#[tokio::test]
async fn stdout_over_the_limit_is_a_format_error_and_keeps_the_state() {
    let fx = Fixture::new();
    let id = fx.observer("true\n", &[]);
    let runner = FakeRunner::new(|spec| {
        let kept = vec![b'a'; spec.stdout_limit];
        Ok(ScriptExit {
            end: ScriptEnd::Exited(0),
            stdout: kept,
            stdout_total: (MAX_STDOUT_BYTES + 1) as u64,
            stderr: Vec::new(),
            stderr_total: 0,
        })
    });
    let worker = Worker::new(fx.api(), runner, fx.options());

    let handled = worker.run_once().await.unwrap().unwrap();

    assert_eq!(
        handled.report.outcome,
        ObserverRunOutcome::OutputTooLarge { exit_code: 0 }
    );
    assert!(handled.report.stdout.len() <= MAX_STDERR_BYTES);
    assert_eq!(fx.status_of(&handled.run_id), RunStatus::InvalidOutput);
    let record = fx.record(&id);
    assert_eq!(record.script_state, None);
    assert_eq!(record.consecutive_failures, 1);
}

#[tokio::test]
async fn a_real_script_printing_too_much_is_a_format_error() {
    let fx = Fixture::new();
    fx.observer("head -c 1100000 /dev/zero | tr '\\000' a\n", &[]);
    let worker = Worker::new(fx.api(), ProcessRunner, fx.options());

    let handled = worker.run_once().await.unwrap().unwrap();

    assert_eq!(
        handled.report.outcome,
        ObserverRunOutcome::OutputTooLarge { exit_code: 0 }
    );
    assert_eq!(fx.status_of(&handled.run_id), RunStatus::InvalidOutput);
}

/// Whether process `pid` is gone (or a zombie nobody waits for any more).
fn process_gone(pid: i32) -> bool {
    match fs::read_to_string(format!("/proc/{pid}/stat")) {
        Err(_) => true,
        Ok(stat) => stat
            .rsplit_once(')')
            .is_some_and(|(_, rest)| rest.trim_start().starts_with('Z')),
    }
}

fn wait_until_gone(pid: i32) -> bool {
    let started = Instant::now();
    while started.elapsed() < StdDuration::from_secs(5) {
        if process_gone(pid) {
            return true;
        }
        std::thread::sleep(StdDuration::from_millis(50));
    }
    false
}

fn pid_after(text: &str, label: &str) -> i32 {
    text.lines()
        .find_map(|line| line.strip_prefix(label))
        .and_then(|pid| pid.trim().parse().ok())
        .unwrap_or_else(|| panic!("no '{label}' line in {text:?}"))
}

#[tokio::test]
async fn a_script_past_its_time_limit_is_killed_with_its_children() {
    let fx = Fixture::new();
    let id = fx.observer("sleep 30 &\necho \"child $!\" >&2\nsleep 30\n", &[]);
    let worker = Worker::new(fx.api(), ProcessRunner, fx.options());
    let mut run = fx
        .api()
        .claim(&ObserverClaimRequest::default())
        .await
        .unwrap()
        .unwrap();
    run.timeout_secs = 1;

    let started = Instant::now();
    let report = worker.execute(&run).await;

    assert!(
        started.elapsed() < StdDuration::from_secs(10),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(report.outcome, ObserverRunOutcome::TimedOut);
    let child = pid_after(&report.stderr, "child ");
    assert!(
        wait_until_gone(child),
        "the script's child {child} survived"
    );
    let finished = fx
        .service
        .finish_observer_run(&RunId::parse(&run.run_id).unwrap(), report)
        .unwrap();
    assert_eq!(finished.status, RunStatus::TimedOut);
    assert_eq!(fx.record(&id).script_state, None);
}

#[tokio::test]
async fn a_background_process_holding_stdout_does_not_hang_the_worker() {
    let fx = Fixture::new();
    fx.observer(
        "sleep 30 &\necho \"child $!\" >&2\nprintf '{\"state\": {\"done\": true}}'\n",
        &[],
    );
    let worker = Worker::new(fx.api(), ProcessRunner, fx.options());

    let started = Instant::now();
    let handled = worker.run_once().await.unwrap().unwrap();

    assert!(
        started.elapsed() < StdDuration::from_secs(10),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(
        handled.report.outcome,
        ObserverRunOutcome::Exited { exit_code: 0 }
    );
    assert_eq!(handled.accepted.unwrap().status, "succeeded");
    let child = pid_after(&handled.report.stderr, "child ");
    assert!(
        wait_until_gone(child),
        "the background process {child} survived the run"
    );
}

#[tokio::test]
async fn a_background_process_holding_stdout_past_the_limit_ends_with_it() {
    let fx = Fixture::new();
    // The script's own shell waits for a child that never ends.
    fx.observer("( sleep 30; echo late ) &\nwait\n", &[]);
    let worker = Worker::new(fx.api(), ProcessRunner, fx.options());
    let mut run = fx
        .api()
        .claim(&ObserverClaimRequest::default())
        .await
        .unwrap()
        .unwrap();
    run.timeout_secs = 1;

    let started = Instant::now();
    let report = worker.execute(&run).await;

    assert!(
        started.elapsed() < StdDuration::from_secs(10),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(report.outcome, ObserverRunOutcome::TimedOut);
}

// ---------------------------------------------------------------------------
// The claim loop (U6)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn after_a_held_empty_claim_the_worker_claims_again_at_once() {
    // A claim the server held longer than the pause is followed by the
    // next at once (0, 400, 800 ms; with a pause after each: 0, 700 ms);
    // one it answered at once (an older server, or one that stops) waits
    // out the pause instead of looping (0, 300, 600, 900 ms).
    let pause = StdDuration::from_millis(300);
    let window = StdDuration::from_millis(1000);
    for (hold, claims_in_window) in [
        (StdDuration::from_millis(400), 3..=3),
        (StdDuration::ZERO, 3..=5),
    ] {
        let fx = Fixture::new();
        let api = Arc::new(NoRunApi {
            hold,
            claims: AtomicUsize::new(0),
        });
        let worker = Worker::new(
            Arc::clone(&api),
            FakeRunner::exiting(0, "", ""),
            fx.options(),
        );

        worker
            .serve(false, pause, tokio::time::sleep(window))
            .await
            .unwrap();

        let claims = api.claims.load(Ordering::SeqCst);
        assert!(
            claims_in_window.contains(&claims),
            "{claims} claims held {hold:?} each"
        );
    }
}

// ---------------------------------------------------------------------------
// The worker key
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_refused_key_stops_the_worker() {
    let fx = Fixture::new();
    let worker = Worker::new(
        RefusingApi(|| ClientError::Unauthorized),
        FakeRunner::exiting(0, "", ""),
        fx.options(),
    );

    let stopped = worker
        .serve(false, StdDuration::from_millis(10), std::future::pending())
        .await;

    assert!(matches!(stopped, Err(WorkerStop::CredentialRefused(_))));
}

#[tokio::test]
async fn a_server_without_worker_routes_stops_the_worker_and_names_the_fix() {
    let fx = Fixture::new();
    let worker = Worker::new(
        RefusingApi(|| ClientError::NotFound),
        FakeRunner::exiting(0, "", ""),
        fx.options(),
    );

    let stopped = worker
        .serve(false, StdDuration::from_millis(10), std::future::pending())
        .await;

    let reason = stopped.unwrap_err().to_string();
    assert!(reason.contains("server.internal.bind"), "{reason}");
    assert!(
        reason.contains("server.observer.placement: server"),
        "{reason}"
    );
}

/// The name of this test, as the test harness filters it.
const KEY_TEST: &str = "observers_worker::the_worker_key_never_reaches_a_real_script";

#[tokio::test]
async fn the_worker_key_never_reaches_a_real_script() {
    let Ok(key) = std::env::var(OBSERVER_WORKER_KEY_ENV) else {
        // Run this test again in a process that holds a key, as the worker
        // the server starts does. Not `set_var`: tests share the process.
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([KEY_TEST, "--exact", "--test-threads=1"])
            .env(OBSERVER_WORKER_KEY_ENV, format!("nsw.server.{SENTINEL}"))
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&child.stdout);
        assert!(child.status.success(), "{stdout}");
        assert!(stdout.contains("1 passed"), "{stdout}");
        return;
    };
    let fx = Fixture::new();
    fx.observer("env >&2\nprintf '{\"state\": {}}'\n", &[]);
    let worker = Worker::new(fx.api(), ProcessRunner, fx.options());

    let handled = worker.run_once().await.unwrap().unwrap();

    let printed = &handled.report.stderr;
    assert!(printed.contains("NARSOR_TOKEN="), "{printed}");
    assert!(!printed.contains(OBSERVER_WORKER_KEY_ENV), "{printed}");
    assert!(!printed.contains(&key), "{printed}");
    assert!(!printed.contains(SENTINEL), "{printed}");
}

#[test]
fn the_worker_refuses_a_secrets_directory_open_to_others() {
    let fx = Fixture::new();
    let secrets = fx.secrets_dir(&[]);
    set_mode(&secrets, 0o755);

    assert!(check_secrets_dir(&secrets).is_err());

    set_mode(&secrets, 0o700);
    assert!(check_secrets_dir(&secrets).is_ok());
}

#[test]
fn root_is_never_the_script_user() {
    assert!(ScriptUser::lookup("root").is_err());
    assert!(ScriptUser::lookup("no-such-user-narsor-test").is_err());
}

/// Needs root (or CAP_SETUID, CAP_SETGID, CAP_CHOWN and CAP_KILL) and an
/// unprivileged system user named by `NARSOR_TEST_SCRIPT_USER`, e.g.
/// `sudo NARSOR_TEST_SCRIPT_USER=nobody cargo test -- --ignored script_user`.
#[tokio::test]
#[ignore = "needs root and a second system user (NARSOR_TEST_SCRIPT_USER)"]
async fn a_script_user_cannot_read_the_worker_environment_or_secrets() {
    let name = std::env::var("NARSOR_TEST_SCRIPT_USER").expect("NARSOR_TEST_SCRIPT_USER");
    let user = ScriptUser::lookup(&name).unwrap();
    let fx = Fixture::new();
    set_mode(&fx.root, 0o711);
    set_mode(&fx.root.join("work"), 0o711);
    let secrets = fx.secrets_dir(&[("jira-token", SENTINEL)]);
    // The worker's environment holds its key; here the worker is this
    // process.
    let script = format!(
        "id -u\n\
         cat /proc/{worker}/environ && echo READ-WORKER-ENV\n\
         ls {secrets} && echo LISTED-SECRETS\n\
         cat {secrets}/jira-token && echo READ-SECRET\n\
         touch \"$HOME/left-behind\"\n\
         printf '{{\"state\": {{}}}}' >&2\n",
        worker = std::process::id(),
        secrets = secrets.display()
    );
    fx.observer(&script, &[]);
    let mut options = fx.options();
    options.script_user = Some(user);
    options.secrets_dir = Some(secrets);
    let worker = Worker::new(fx.api(), ProcessRunner, options);

    let handled = worker.run_once().await.unwrap().unwrap();

    let output = format!("{}{}", handled.report.stdout, handled.report.stderr);
    assert!(output.starts_with(&user.uid.to_string()), "{output}");
    assert!(!output.contains("READ-WORKER-ENV"), "{output}");
    assert!(!output.contains("LISTED-SECRETS"), "{output}");
    assert!(!output.contains("READ-SECRET"), "{output}");
    assert!(!output.contains(SENTINEL));
    assert_eq!(fs::read_dir(fx.root.join("work")).unwrap().count(), 0);
}

#[test]
fn the_processes_of_a_user_are_found_in_proc() {
    let mut child = std::process::Command::new("sleep")
        .arg("30")
        .spawn()
        .unwrap();
    let pid = i32::try_from(child.id()).unwrap();

    let found = processes_of(current_uid());

    child.kill().unwrap();
    child.wait().unwrap();
    assert!(found.contains(&pid), "{pid} not in {found:?}");
    assert!(!found.contains(&i32::try_from(std::process::id()).unwrap()));
    assert!(!processes_of(current_uid()).contains(&pid));
}

/// A script that leaves its process group (`setsid`) still runs as the
/// script user; after the run nothing of that user is left, so it cannot
/// read the environment of the next run. Needs root, like the test above.
#[tokio::test]
#[ignore = "needs root and a second system user (NARSOR_TEST_SCRIPT_USER)"]
async fn a_script_user_process_that_left_its_group_does_not_outlive_the_run() {
    let name = std::env::var("NARSOR_TEST_SCRIPT_USER").expect("NARSOR_TEST_SCRIPT_USER");
    let user = ScriptUser::lookup(&name).unwrap();
    let fx = Fixture::new();
    set_mode(&fx.root, 0o711);
    set_mode(&fx.root.join("work"), 0o711);
    fx.observer(
        "setsid sleep 30 </dev/null >/dev/null 2>&1 &\n\
         echo \"child $!\" >&2\n\
         printf '{\"state\": {}}'\n",
        &[],
    );
    let mut options = fx.options();
    options.script_user = Some(user);
    let worker = Worker::new(fx.api(), ProcessRunner, options);

    let handled = worker.run_once().await.unwrap().unwrap();

    let child = pid_after(&handled.report.stderr, "child ");
    assert!(wait_until_gone(child), "the daemonized {child} survived");
    assert!(processes_of(user.uid).is_empty());
}

/// A process of the script user that runs before a claim — left by an
/// earlier worker, say — is killed before a run is claimed.
#[tokio::test]
#[ignore = "needs root and a second system user (NARSOR_TEST_SCRIPT_USER)"]
async fn a_leftover_script_user_process_is_killed_before_the_claim() {
    use std::os::unix::process::CommandExt as _;
    let name = std::env::var("NARSOR_TEST_SCRIPT_USER").expect("NARSOR_TEST_SCRIPT_USER");
    let user = ScriptUser::lookup(&name).unwrap();
    let fx = Fixture::new();
    set_mode(&fx.root, 0o711);
    set_mode(&fx.root.join("work"), 0o711);
    let mut leftover = std::process::Command::new("sleep")
        .arg("30")
        .uid(user.uid)
        .gid(user.gid)
        .process_group(0)
        .spawn()
        .unwrap();
    fx.observer("printf '{\"state\": {}}'\n", &[]);
    let mut options = fx.options();
    options.script_user = Some(user);
    let worker = Worker::new(fx.api(), ProcessRunner, options);

    let handled = worker.run_once().await.unwrap();

    assert!(handled.is_some());
    let _ = leftover.wait();
    assert!(processes_of(user.uid).is_empty());
}

/// Set by `a_non_root_worker_with_cap_kill_ends_only_the_script_users_processes`
/// for the helper it runs as the worker user: `<uid>:<gid>` of the script user.
const KILL_HELPER_ENV: &str = "NARSOR_TEST_KILL_HELPER_SCRIPT_USER";

/// The test filter that runs exactly `name` in this module.
fn this_module_test(name: &str) -> String {
    let path = module_path!();
    let module = path.split_once("::").map_or(path, |(_, rest)| rest);
    format!("{module}::{name}")
}

/// Whether the effective capability set of this process holds `CAP_KILL`.
fn holds_cap_kill() -> bool {
    const CAP_KILL: u32 = 5;
    let status = fs::read_to_string("/proc/self/status").unwrap();
    let effective = status
        .lines()
        .find_map(|line| line.strip_prefix("CapEff:"))
        .map(str::trim)
        .unwrap();
    u64::from_str_radix(effective, 16).unwrap() & (1 << CAP_KILL) != 0
}

/// The worker side of the test below: runs as a non-root worker user that
/// holds `CAP_KILL` (and the switch of user) only as ambient capabilities,
/// like a server service that grants them (docs/operations/observer-worker.md).
/// Does nothing unless that test runs it.
#[test]
#[ignore = "run by a_non_root_worker_with_cap_kill_ends_only_the_script_users_processes"]
fn kill_helper_as_a_non_root_worker() {
    let Ok(ids) = std::env::var(KILL_HELPER_ENV) else {
        return;
    };
    let (uid, gid) = ids.split_once(':').unwrap();
    let user = ScriptUser {
        uid: uid.parse().unwrap(),
        gid: gid.parse().unwrap(),
    };
    assert_ne!(current_uid(), 0, "the helper must not run as root");
    assert!(
        holds_cap_kill(),
        "the helper must hold CAP_KILL, or the test proves nothing"
    );
    kill_all_processes_of(user).unwrap();
}

/// A worker that is not root keeps its capabilities across the switch to
/// the script user; the helper process that kills the script user's
/// processes must give up `CAP_KILL` before `kill(-1)`, or it kills every
/// process on the host. Needs root, `setpriv`, and three distinct
/// unprivileged users: `NARSOR_TEST_SCRIPT_USER`, `NARSOR_TEST_WORKER_USER`
/// (runs the helper; must be able to execute this test binary) and
/// `NARSOR_TEST_THIRD_USER` (whose process must survive), e.g.
/// `sudo NARSOR_TEST_SCRIPT_USER=nobody NARSOR_TEST_WORKER_USER=… \
///  NARSOR_TEST_THIRD_USER=… cargo test -- --ignored cap_kill`.
#[test]
#[ignore = "needs root, setpriv and three system users (NARSOR_TEST_SCRIPT_USER, NARSOR_TEST_WORKER_USER, NARSOR_TEST_THIRD_USER)"]
fn a_non_root_worker_with_cap_kill_ends_only_the_script_users_processes() {
    use std::os::unix::process::CommandExt as _;
    let lookup = |variable: &str| {
        let name = std::env::var(variable).expect(variable);
        ScriptUser::lookup(&name).unwrap()
    };
    let script = lookup("NARSOR_TEST_SCRIPT_USER");
    let worker = lookup("NARSOR_TEST_WORKER_USER");
    let third = lookup("NARSOR_TEST_THIRD_USER");
    assert_eq!(current_uid(), 0, "needs root to start the users' processes");
    let spawn_sleep_as = |user: ScriptUser| {
        std::process::Command::new("sleep")
            .arg("30")
            .uid(user.uid)
            .gid(user.gid)
            .process_group(0)
            .spawn()
            .unwrap()
    };
    let mut bystander = spawn_sleep_as(third);
    let mut leftover = spawn_sleep_as(script);
    let bystander_pid = i32::try_from(bystander.id()).unwrap();
    let leftover_pid = i32::try_from(leftover.id()).unwrap();

    let status = std::process::Command::new("setpriv")
        .arg(format!("--reuid={}", worker.uid))
        .arg(format!("--regid={}", worker.gid))
        .arg("--clear-groups")
        .arg("--inh-caps=+kill,+setuid,+setgid")
        .arg("--ambient-caps=+kill,+setuid,+setgid")
        .arg(std::env::current_exe().unwrap())
        .args([
            "--exact",
            &this_module_test("kill_helper_as_a_non_root_worker"),
        ])
        .args(["--ignored", "--test-threads=1"])
        .env(KILL_HELPER_ENV, format!("{}:{}", script.uid, script.gid))
        .status()
        .unwrap();

    let bystander_alive = !process_gone(bystander_pid);
    let leftover_ended = wait_until_gone(leftover_pid);
    for child in [&mut bystander, &mut leftover] {
        let _ = child.kill();
        let _ = child.wait();
    }
    assert!(status.success(), "the helper run failed: {status}");
    assert!(
        bystander_alive,
        "the third user's process {bystander_pid} was killed"
    );
    assert!(
        leftover_ended,
        "the script user's process {leftover_pid} survived"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_script_of_a_task_its_owner_stops_is_killed_at_once() {
    // Covers AE2, R4: the script would run for minutes; the worker ends it
    // when the owner stops the task, and sends no result.
    let fx = Fixture::new();
    let pid_file = fx.root.join("pid");
    let script = format!("echo $$ > {}\nsleep 300\n", pid_file.display());
    let (pair, task) = fx.queue_observer(&script);
    running(&fx.service, &task);
    let worker = Worker::new(fx.api(), ProcessRunner, fx.options());
    let handled = tokio::spawn(async move { worker.run_once().await });
    let pid = wait_for_pid(&pid_file).await;

    fx.service
        .submit_operator_command(
            &owner(),
            task.as_str(),
            SubmitOperatorCommandRequest {
                command: OperatorCommand::StopStep,
                idempotency_key: "stop-1".into(),
                expected_generation: None,
            },
        )
        .unwrap();

    let handled = tokio::time::timeout(StdDuration::from_secs(20), handled)
        .await
        .expect("the worker does not wait for the script")
        .unwrap()
        .unwrap();
    assert_eq!(handled, None, "no result is sent");
    assert!(fx.record(&pair).active_run.is_none());
    assert!(wait_until_gone(pid), "the script still runs");
}

#[tokio::test]
async fn a_script_finishes_when_the_server_cannot_say_whether_its_run_ended() {
    // An older server has no such route; one that restarts does not answer.
    let errors: [fn() -> ClientError; 2] = [
        || ClientError::NotFound,
        || ClientError::Server("the server restarts".into()),
    ];
    let fx = Fixture::new();
    for ended in errors {
        let due = DueApi::new();
        due.next("sleep 0.3\necho finished\n", &[]);
        let worker = Worker::new(NoEndedApi { due, ended }, ProcessRunner, fx.options());

        let handled = worker.run_once().await.unwrap();

        let handled = handled.unwrap_or_else(|| panic!("{:?}: the script was killed", ended()));
        assert_eq!(handled.report.stdout.trim(), "finished", "{:?}", ended());
    }
}

/// The pid the script wrote to `path`, once it did.
async fn wait_for_pid(path: &Path) -> i32 {
    for _ in 0..500 {
        let written = fs::read_to_string(path).unwrap_or_default();
        if let Ok(pid) = written.trim().parse() {
            return pid;
        }
        tokio::time::sleep(StdDuration::from_millis(20)).await;
    }
    panic!("the script did not start");
}

/// A `tracing` writer that keeps what the worker logs.
#[derive(Clone, Default)]
struct LogBuffer(Arc<Mutex<Vec<u8>>>);

impl io::Write for LogBuffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl LogBuffer {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

/// What the worker logs while it handles one run of a script that exits
/// with `code` and prints `stderr`.
async fn log_of_run(code: i32, stderr: &str) -> (String, String) {
    let fx = Fixture::new();
    let secrets = fx.secrets_dir(&[("jira-token", SENTINEL)]);
    fx.observer("true\n", &[("jira-token", "JIRA_TOKEN")]);
    let mut options = fx.options();
    options.secrets_dir = Some(secrets);
    let worker = Worker::new(fx.api(), FakeRunner::exiting(code, "", stderr), options);
    let buffer = LogBuffer::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer({
            let buffer = buffer.clone();
            move || buffer.clone()
        })
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let handled = worker.run_once().await.unwrap().expect("a run was due");
    (handled.run_id.to_string(), buffer.text())
}

#[tokio::test]
async fn a_failed_script_writes_one_bounded_masked_warning_with_its_exit_code() {
    let stderr = format!(
        "first {SENTINEL}\nsecond\n{}\nfourth-line\nfifth-line\n",
        "x".repeat(2000)
    );

    let (run_id, log) = log_of_run(3, &stderr).await;

    let warnings: Vec<&str> = log
        .lines()
        .filter(|line| {
            line.contains("WARN")
                && line.contains("narsor_observer_worker")
                && line.contains("script")
        })
        .collect();
    assert_eq!(warnings.len(), 1, "{log}");
    let line = warnings[0];
    assert!(line.contains(&run_id), "{line}");
    assert!(line.contains("exit code 3"), "{line}");
    assert!(line.contains("second"), "{line}");
    assert!(!line.contains("fourth-line"), "{line}");
    assert!(!line.contains(SENTINEL), "{line}");
    assert!(line.contains(MASK), "{line}");
    let shown_stderr = line
        .split_once("stderr: ")
        .and_then(|(_, rest)| rest.rsplit_once(')'))
        .map(|(stderr, _)| stderr)
        .unwrap_or_else(|| panic!("no stderr in {line}"));
    assert!(shown_stderr.contains("xxx"), "{line}");
    assert!(
        shown_stderr.len() <= 500,
        "{} characters of stderr",
        shown_stderr.len()
    );
}

#[tokio::test]
async fn a_successful_script_writes_no_failure_warning() {
    let (_, log) = log_of_run(0, "noise\n").await;

    let worker_warnings: Vec<&str> = log
        .lines()
        .filter(|line| line.contains("WARN") && line.contains("narsor_observer_worker"))
        .collect();
    assert!(worker_warnings.is_empty(), "{log}");
}
