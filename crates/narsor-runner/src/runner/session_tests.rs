//! The runner's own decisions, driven in-process (U3, U5, U7, R8, R13, R22).
//!
//! A [`Session`] here is the one [`super::run`] assembles, on a temporary
//! task storage, with three things in-process instead of in a child
//! process: agent actions answer from [`Agent`], the conductor answers from
//! [`Conductor`], and a harness binary is looked for on a `PATH` of empty
//! files ([`HarnessProbe::on_path`]). No credential is mounted, so the
//! session never reaches a control plane: what it would report is read off
//! [`Session::snapshot`], and what a poll answer would carry goes straight
//! to [`Session::follow_default_harness`], [`Session::take_input`] and
//! [`Session::settle_command`], in the order [`Session::absorb`] takes it.
//!
//! What the control plane does with a snapshot, a verdict or a read is
//! tested with the protocol (`tests/controller_protocol.rs`).

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::sync::Notify;

use super::conductor::{ConductorHost, HarnessProbe};
use super::storage::CommandVerdict;
use super::*;
use crate::conductor::{
    ChatAuthor, ConductorAnswer, ConductorInvoker, ConductorView, Invocation, InvocationOutcome,
    ProposalState,
};
use crate::controller_client::{
    ConductorReadRequest, DeliveredOperatorCommand, HarnessUsageReport, UsageLimit,
};
use crate::domain::{
    ActionConfig, ActionError, ActionResult, ConductorPurpose, EventData, GitIdentity,
    ResolvedEnvironment, ResourceProfile, TaskRepository, TaskRepositorySource, TaskWorkspace,
};
use crate::engine::{ActionExecutor, ActionKind, ActionOutcome, ActionRequest, UsageReporter};
use narsor_protocol::controller::{AttentionKind, OperatorCommand, ReportedGate};

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

/// How long a test waits for in-process work (a pass, the conductor) that
/// it has no handle on.
const PATIENCE: Duration = Duration::from_secs(10);

/// The owner every command here is from.
const OWNER: &str = "owner@example.com";

/// A temporary directory that deletes itself.
struct TempRoot(PathBuf);

impl TempRoot {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("narsor-session-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&path).expect("create the temporary root");
        Self(path)
    }

    fn dir(&self, name: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::create_dir_all(&path).expect("create a directory");
        path
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// The default contract, with passwd and group files under `root` that
/// name this process's uid and gid: the tests do not depend on the host's
/// `/etc`.
fn test_contract(root: &TempRoot) -> BaseImageContract {
    // SAFETY: `geteuid` and `getegid` have no preconditions and cannot fail.
    let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
    let passwd_file = root.0.join("passwd");
    let group_file = root.0.join("group");
    fs::write(
        &passwd_file,
        format!("narsor:x:{uid}:{gid}::/nonexistent:/bin/sh\n"),
    )
    .expect("write passwd");
    fs::write(&group_file, format!("narsor:x:{gid}:\n")).expect("write group");
    BaseImageContract {
        passwd_file,
        group_file,
        ..BaseImageContract::default()
    }
}

/// A `PATH` of one directory holding an empty executable file per
/// `program`: a harness that needs one of them is found, any other is not.
/// Nothing is ever run from it.
fn harness_path(root: &TempRoot, programs: &[&str]) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let bin = root.dir(&format!("bin-{}", uuid::Uuid::new_v4()));
    for program in programs {
        let path = bin.join(program);
        fs::write(&path, "").expect("write a program");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("make it executable");
    }
    bin
}

/// What the in-process agent does on one call.
#[derive(Clone)]
enum Reply {
    /// Answers with this label.
    Label(&'static str),
    /// Answers with this label and these variables.
    Variables(&'static str, Value),
    /// Never answers: the step runs until its pass is dropped.
    Hang,
    /// Answers with this label once the notify is opened.
    After(Arc<Notify>, &'static str),
    /// Reports these usage limits, in order, then answers with this label,
    /// as the agent executor does with what its harness reported.
    Reports(Vec<HarnessUsageReport>, &'static str),
    /// Fails, as a harness that exited with an error.
    Fail,
    /// Answers with text that names no output label.
    Labelless(&'static str),
}

/// One call of the in-process agent.
#[derive(Debug, Clone)]
struct Call {
    prompt: String,
    harness: Option<String>,
    /// The harness session the call continues.
    resume_session: Option<String>,
}

/// The agent actions of a task, answered in-process: each call takes the
/// next reply, and `fallback` once the list is spent.
struct Agent {
    replies: Mutex<VecDeque<Reply>>,
    fallback: Reply,
    calls: Mutex<Vec<Call>>,
    /// The usage reporter of the last session's engine the agent joined.
    usage: Mutex<Option<Arc<dyn UsageReporter>>>,
}

impl Agent {
    fn new(replies: Vec<Reply>, fallback: Reply) -> Arc<Self> {
        Arc::new(Self {
            replies: Mutex::new(replies.into()),
            fallback,
            calls: Mutex::new(Vec::new()),
            usage: Mutex::new(None),
        })
    }

    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }

    fn harnesses(&self) -> Vec<String> {
        self.calls()
            .into_iter()
            .map(|call| call.harness.unwrap_or_default())
            .collect()
    }
}

impl ActionExecutor for Agent {
    fn execute<'a>(
        &'a self,
        request: ActionRequest<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<ActionOutcome, ActionError>> + Send + 'a>> {
        let ActionConfig::Agent(config) = request.action else {
            panic!("only agent actions run here");
        };
        self.calls.lock().unwrap().push(Call {
            prompt: config.prompt.to_string(),
            harness: config.harness_step.harness.clone(),
            resume_session: config
                .harness_step
                .parameters
                .get("resume_session")
                .and_then(Value::as_str)
                .map(str::to_string),
        });
        let reply = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| self.fallback.clone());
        let completed = |label: &str, variables: Value| {
            Ok(ActionOutcome::Completed(ActionResult {
                output_label: label.to_string(),
                data: json!({}),
                variables: variables.as_object().cloned().unwrap_or_default(),
                ..ActionResult::default()
            }))
        };
        Box::pin(async move {
            match reply {
                Reply::Label(label) => completed(label, json!({})),
                Reply::Variables(label, variables) => completed(label, variables),
                Reply::Hang => std::future::pending().await,
                Reply::After(gate, label) => {
                    gate.notified().await;
                    completed(label, json!({}))
                }
                Reply::Reports(reports, label) => {
                    let reporter = self.usage.lock().unwrap().clone();
                    let reporter = reporter.expect("the session's usage reporter");
                    for report in reports {
                        reporter.report(report);
                    }
                    completed(label, json!({}))
                }
                Reply::Fail => Err(ActionError {
                    message: "the build exited with 3".to_string(),
                    error_type: None,
                    details: None,
                }),
                Reply::Labelless(answer) => Err(ActionError {
                    message: "no output label could be extracted from the agent's answer"
                        .to_string(),
                    error_type: Some(
                        crate::engine::actions::agent::MISSING_OUTPUT_LABEL.to_string(),
                    ),
                    details: Some(json!({ "answer_tail": answer })),
                }),
            }
        })
    }
}

/// The conductor of a task, answered in-process: one answer per kind of
/// request, given every time; a request with none fails, as a harness that
/// cannot answer does.
#[derive(Default)]
struct Conductor {
    answers: HashMap<&'static str, Value>,
    calls: Mutex<Vec<Invocation>>,
}

impl Conductor {
    fn answering(answers: &[(&'static str, Value)]) -> Arc<Self> {
        Arc::new(Self {
            answers: answers.iter().cloned().collect(),
            ..Self::default()
        })
    }

    fn silent() -> Arc<Self> {
        Self::answering(&[])
    }

    fn calls_for(&self, purpose: ConductorPurpose) -> Vec<Invocation> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|call| call.request.purpose == purpose)
            .cloned()
            .collect()
    }
}

/// Which answer a request takes, by what it asks.
fn answer_key(purpose: ConductorPurpose) -> &'static str {
    match purpose {
        ConductorPurpose::AnswerAgentQuestion => "reply",
        ConductorPurpose::DiagnoseFailure => "diagnose",
        ConductorPurpose::ReplyToChat => "reply",
        ConductorPurpose::SummarizeGate => "annotate",
        ConductorPurpose::GenerateTitle => "title",
        ConductorPurpose::ChooseOutput
        | ConductorPurpose::ChooseOutputAfterReprompt
        | ConductorPurpose::DecideFork => "choose",
        ConductorPurpose::Unrecognized => "escalate",
    }
}

impl ConductorInvoker for Conductor {
    fn invoke<'a>(
        &'a self,
        invocation: &'a Invocation,
    ) -> Pin<Box<dyn Future<Output = InvocationOutcome> + Send + 'a>> {
        self.calls.lock().unwrap().push(invocation.clone());
        let answer = self
            .answers
            .get(answer_key(invocation.request.purpose))
            .cloned();
        Box::pin(async move {
            match answer {
                Some(response) => InvocationOutcome::Answered(ConductorAnswer {
                    message: response
                        .get("message")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    response,
                    session_id: None,
                }),
                None => InvocationOutcome::Failed {
                    resume_failed: false,
                    error: "the conductor has no answer for this".to_string(),
                },
            }
        })
    }
}

/// The launch spec of `yaml`, without a workspace, on `harness`, with a
/// title the operator typed: the conductor is not asked to name the task.
fn spec(yaml: &str, harness: &str) -> TaskLaunchSpec {
    untitled(yaml, harness).with_labels(None, Some("A task".to_string()))
}

/// [`spec`] without a title.
fn untitled(yaml: &str, harness: &str) -> TaskLaunchSpec {
    let definition = crate::workflow::load_from_str(yaml).expect("a valid workflow");
    TaskLaunchSpec::new(
        definition.id.clone(),
        definition.version,
        json!({}),
        TaskWorkspace::none(),
        ResolvedEnvironment::harness_only(harness),
        ResourceProfile::new(1000, 2048),
    )
    .with_definition(&definition)
    .expect("snapshot the definition")
}

/// A runner configuration for `storage` whose credential file does not
/// exist: the control plane is never reached.
fn offline_config(root: &TempRoot, storage: &Path, incarnation: &str) -> RunnerConfig {
    RunnerConfig {
        task_id: TaskId::parse("task-1").unwrap(),
        storage: storage.to_path_buf(),
        launch_digest: None,
        environment_digest: None,
        control_plane: "http://control-plane.invalid".to_string(),
        credential_file: root.0.join("no-credential"),
        secrets_dir: None,
        secret_grants: Vec::new(),
        harness_home: HarnessHome::default(),
        component_start: Vec::new(),
        image_outdated: false,
        agent_args: Default::default(),
        conductor_profile: Default::default(),
        incarnation: incarnation.to_string(),
        timing: RunnerTiming {
            problem_report_deadline: Duration::ZERO,
            clean_launch_wait: Duration::from_millis(50),
            retry_min: Duration::from_millis(5),
            retry_max: Duration::from_millis(20),
            ..RunnerTiming::default()
        },
        contract: test_contract(root),
        read_only: false,
        pinned_git_credential_only: false,
        ssh_host_keys: None,
    }
}

/// One incarnation of a runner on a task storage.
struct Fixture {
    session: Session,
    agent: Arc<Agent>,
    conductor: Arc<Conductor>,
    spec: TaskLaunchSpec,
}

impl Fixture {
    /// Assembles the session [`super::run`] would on `storage`, after the
    /// storage is initialized for `spec`.
    fn new(
        root: &TempRoot,
        storage: &Path,
        incarnation: &str,
        spec: &TaskLaunchSpec,
        agent: Arc<Agent>,
        conductor: Arc<Conductor>,
        path: &Path,
    ) -> Self {
        let config = offline_config(root, storage, incarnation);
        let storage = TaskStorage::new(storage);
        storage.prepare().expect("prepare the storage");
        initialize(
            &storage,
            &storage.store(),
            &config.task_id,
            spec,
            None,
            &MountedSecrets::new(None),
            &super::GitClone::local_remotes_for_tests(),
        )
        .expect("initialize the storage");
        let definition = Arc::new(spec.definition().expect("the definition"));
        let link = Link::new(&config);
        let session = assemble_session(
            &config,
            storage,
            link,
            spec,
            definition,
            |engine, reporter| {
                *agent.usage.lock().unwrap() = Some(Arc::clone(reporter));
                engine.with_executor(ActionKind::Agent, agent.clone())
            },
            |engine, _, harness, definition| {
                ConductorHost::assemble_with(
                    engine,
                    harness,
                    definition,
                    conductor.clone(),
                    HarnessProbe::on_path(path.as_os_str()),
                )
            },
        );
        Self {
            session,
            agent,
            conductor,
            spec: spec.clone(),
        }
    }

    /// A fresh storage under `root` for `spec`, on a `PATH` with `claude`.
    fn start(root: &TempRoot, spec: &TaskLaunchSpec, agent: Arc<Agent>) -> Self {
        let path = harness_path(root, &["claude"]);
        Self::new(
            root,
            &root.dir("storage"),
            "pod-1",
            spec,
            agent,
            Conductor::silent(),
            &path,
        )
    }

    /// Decides how to continue and starts the work, as [`Session::begin`]
    /// does before its control loop.
    async fn begin(&mut self) -> Option<RunnerExit> {
        let spec = self.spec.clone();
        self.session
            .start_work(&spec)
            .await
            .expect("start the work")
    }

    /// Waits until the git readings the work asked for are done, and clears
    /// the wake-up they left, so the next one is the next reading.
    async fn readings_settled(&self) {
        let session = &self.session;
        wait_for("the git readings to end", || {
            !session.workspaces.reading_running()
        })
        .await;
        let _ =
            tokio::time::timeout(Duration::ZERO, self.session.readings_changed.notified()).await;
    }

    /// Runs the control loop while `release` lets the step go on, and stops
    /// it when a git reading lands: what the loop asks for after a step.
    async fn drive_until_a_reading_lands(&mut self, release: impl FnOnce()) {
        let changed = Arc::clone(&self.session.readings_changed);
        let drive = self.session.drive();
        tokio::pin!(drive);
        release();
        tokio::select! {
            _ = &mut drive => panic!("the control loop ended"),
            landed = tokio::time::timeout(PATIENCE, changed.notified()) => {
                landed.expect("a git reading lands after the step");
            }
        }
    }

    fn execution_id(&self) -> String {
        self.session.execution_id.clone().expect("an execution")
    }

    fn execution(&self) -> WorkflowExecution {
        self.session
            .engine
            .store()
            .load_execution(&self.execution_id())
            .expect("load the execution")
    }

    fn status(&self) -> ExecutionStatus {
        self.execution().status
    }

    fn events(&self) -> Vec<EventData> {
        self.session
            .engine
            .store()
            .event_log(&self.execution_id())
            .read_all()
            .expect("read the events")
            .into_iter()
            .map(|event| event.data)
            .collect()
    }

    fn snapshot(&mut self) -> RunnerSnapshot {
        self.session.snapshot(None, false).expect("a snapshot")
    }

    fn attention_kinds(&mut self) -> Vec<AttentionKind> {
        self.snapshot()
            .attention
            .into_iter()
            .map(|item| item.kind)
            .collect()
    }

    /// What an owner's read of the conductor would be answered with.
    fn conductor_view(&self) -> ConductorView {
        self.conductor_view_of(None)
    }

    /// The conductor's view with the chat of `thread` (the main thread when
    /// none is named).
    fn conductor_view_of(&self, thread: Option<&str>) -> ConductorView {
        reader::conductor_view(
            self.session.engine.store(),
            &self.execution_id(),
            &ConductorReadRequest {
                request_id: "read-1".to_string(),
                after: 0,
                limit: 200,
                thread: thread.map(str::to_string),
            },
            self.session.describe_conductor(),
        )
        .expect("read the conductor")
    }

    /// Waits until no pass drives the execution.
    async fn settled(&mut self) {
        if let Some(pass) = self.session.pass.take() {
            let _ = tokio::time::timeout(PATIENCE, pass)
                .await
                .expect("the pass ends");
        }
        let session = &self.session;
        wait_for("the conductor's pass to end", || {
            !session.conductor.passes().active()
        })
        .await;
    }

    /// Waits until the agent has been called `count` times.
    async fn agent_called(&self, count: usize) {
        let agent = &self.agent;
        wait_for("the agent's call", || agent.calls().len() >= count).await;
    }

    async fn command(&mut self, id: &str, command: OperatorCommand) -> CommandVerdict {
        self.session
            .settle_command(DeliveredOperatorCommand {
                command_id: id.to_string(),
                requested_by: OWNER.to_string(),
                command,
            })
            .await
            .expect("settle the command")
    }

    async fn applied(&mut self, id: &str, command: OperatorCommand) {
        let verdict = self.command(id, command).await;
        assert!(verdict.applied, "{id}: {verdict:?}");
    }

    async fn rejected(&mut self, id: &str, command: OperatorCommand) -> String {
        let verdict = self.command(id, command).await;
        assert!(!verdict.applied, "{id}: {verdict:?}");
        verdict.detail.expect("the reason")
    }

    /// The owner's answer to the gate the execution waits at.
    fn answer_gate(&mut self, input_id: &str) -> InputVerdict {
        let pending = self
            .session
            .pending_input_id()
            .expect("read the pending input")
            .expect("a gate");
        self.session
            .take_input(DeliveredInput {
                input_id: input_id.to_string(),
                pending_input_id: pending,
                delivery: narsor_protocol::api::HumanInputDeliveryDto {
                    chosen_label: Some("ok".to_string()),
                    ..Default::default()
                },
                observer: None,
            })
            .expect("take the answer")
    }
}

/// Polls `check` until it holds, for at most [`PATIENCE`].
async fn wait_for(what: &str, mut check: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + PATIENCE;
    while !check() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn restart(note: Option<&str>, failure_key: Option<&str>) -> OperatorCommand {
    OperatorCommand::RestartStep {
        note: note.map(str::to_string),
        failure_key: failure_key.map(str::to_string),
    }
}

fn interruptions(events: &[EventData]) -> usize {
    events
        .iter()
        .filter(|data| {
            matches!(data, EventData::Error { message, .. } if message.contains("will not be replayed"))
        })
        .count()
}

fn available(harness: &str) -> Option<TaskDefaultHarness> {
    Some(TaskDefaultHarness::Available {
        harness: harness.to_string(),
    })
}

/// One agent step.
const ONE_STEP: &str = r#"
schema: v2
name: one-step
version: 1
states:
  work:
    action:
      type: agent
      message: Do the work.
    choices:
      done: { next: completed }
  completed:
    description: Done.
terminal_states: { completed: completed }
"#;

/// Two agent steps.
const TWO_STEPS: &str = r#"
schema: v2
name: two-steps
version: 1
states:
  one:
    action:
      type: agent
      message: First.
    choices:
      done: { next: two }
  two:
    action:
      type: agent
      message: Second.
    choices:
      done: { next: completed }
  completed:
    description: Done.
terminal_states: { completed: completed }
"#;

/// An agent step, then an owner's gate.
const GATED: &str = r#"
schema: v2
name: gated
version: 1
states:
  think:
    action:
      type: agent
      message: Think about it.
    choices:
      done: { next: gate }
  gate:
    action:
      type: agent
      message: Gate.
    choices:
      ok: { next: approve }
      rejected: { next: approve }
  approve:
    action:
      type: decision
      by: human
      message: Ship it?
    choices:
      ok: { next: review }
      rejected: { next: failed }
  review:
    action:
      type: agent
      message: Review it.
    choices:
      done: { next: completed }
  completed:
    description: Done.
  failed:
    description: Rejected.
terminal_states:
  completed: completed
  failed: failed
"#;

// ---------------------------------------------------------------------------
// Offline progress (R5, R14)
// ---------------------------------------------------------------------------

/// Work never waits for the control plane: a runner that cannot reach it
/// runs the task to its end, each step once, and the snapshot it reports
/// once it can is built from storage, at the latest event.
#[tokio::test]
async fn an_offline_runner_keeps_working_and_its_snapshot_has_the_latest_cursor() {
    let root = TempRoot::new();
    let agent = Agent::new(vec![], Reply::Label("done"));
    let mut fixture = Fixture::start(&root, &spec(TWO_STEPS, "claude-code"), agent);
    assert!(fixture.session.link.client().is_none(), "no control plane");

    assert_eq!(fixture.begin().await, None);
    fixture.settled().await;

    assert_eq!(fixture.status(), ExecutionStatus::Completed);
    let prompts: Vec<String> = fixture
        .agent
        .calls()
        .into_iter()
        .map(|call| call.prompt)
        .collect();
    assert_eq!(prompts.len(), 2, "no step ran twice: {prompts:?}");
    let last = fixture
        .session
        .engine
        .store()
        .event_log(&fixture.execution_id())
        .last_sequence()
        .unwrap()
        .expect("events");
    let snapshot = fixture.snapshot();
    assert_eq!(snapshot.execution_status, ExecutionStatus::Completed);
    assert_eq!(snapshot.event_cursor, last);
}

/// A refused credential is read again from its file and renewed before
/// anything else; failures back off, up to the longest delay.
#[test]
fn a_refused_credential_is_renewed_and_failures_back_off() {
    let root = TempRoot::new();
    let mut config = offline_config(&root, &root.dir("storage"), "pod-1");
    config.timing.retry_min = Duration::from_millis(100);
    config.timing.retry_max = Duration::from_millis(250);
    fs::write(&config.credential_file, "first\n").unwrap();
    let mut link = Link::new(&config);
    assert!(link.client().is_some());
    assert!(!link.renew_due(config.timing.renew_margin));

    link.failed(&ClientError::Unauthorized, &config.timing);
    assert!(link.client.is_none(), "the credential is read again");
    assert!(link.renew_due(config.timing.renew_margin), "renewal first");
    let delays: Vec<Duration> = (0..3)
        .map(|_| {
            let before = Instant::now();
            link.failed(&ClientError::Unauthorized, &config.timing);
            link.next_attempt - before
        })
        .collect();
    // Doubled from the shortest, then capped at the longest, and spread
    // over the upper half of each step.
    for (delay, step) in delays.iter().zip([200, 250, 250]) {
        let step = Duration::from_millis(step);
        assert!(
            *delay >= step / 2 && *delay < step + Duration::from_millis(50),
            "{delays:?}"
        );
    }

    fs::write(&config.credential_file, "reissued\n").unwrap();
    assert!(
        link.client().is_some(),
        "a remounted credential is picked up"
    );
    link.succeeded();
    assert!(link.ready());
    link.renewal_wanted = false;
    link.expires_at = Some(Utc::now() + chrono::Duration::seconds(60));
    assert!(
        link.renew_due(Duration::from_secs(5 * 60)),
        "renewed ahead of its expiry"
    );
}

/// A `503` as the control plane sends it when the task store fails: the
/// code, and `Retry-After` when `retry_after` is set.
fn store_unavailable(retry_after: Option<u64>) -> ClientError {
    ClientError::Degraded {
        code: "store_unavailable".to_string(),
        message: "the task store cannot be read".to_string(),
        retry_after: retry_after.map(Duration::from_secs),
    }
}

/// Runs `wait` a thousand times and returns the shortest and longest.
fn spread_of(mut wait: impl FnMut() -> Duration) -> (Duration, Duration) {
    let waits: Vec<Duration> = (0..1000).map(|_| wait()).collect();
    let shortest = *waits.iter().min().unwrap();
    let longest = *waits.iter().max().unwrap();
    (shortest, longest)
}

/// Without a `Retry-After` the wait lies between half the base and the base
/// of its step, so runners that failed together do not return together.
#[test]
fn a_failed_request_waits_a_spread_part_of_its_backoff_step() {
    let timing = RunnerTiming {
        retry_min: Duration::from_millis(100),
        retry_max: Duration::from_secs(1),
        ..RunnerTiming::default()
    };
    let steps = [
        (1, 100),
        (2, 200),
        (3, 400),
        (4, 800),
        (5, 1000),
        (40, 1000),
    ];
    for (failures, base) in steps {
        let base = Duration::from_millis(base);
        let (shortest, longest) =
            spread_of(|| backoff::retry_wait(&timing, failures, None, &mut backoff::random_unit));
        assert!(shortest >= base / 2, "attempt {failures}: {shortest:?}");
        assert!(longest <= base, "attempt {failures}: {longest:?}");
        assert_ne!(shortest, longest, "attempt {failures} does not spread");
    }
}

/// A `Retry-After` is a lower limit, and the wait still spreads above it, so
/// runners that got the same answer do not return at the same moment. The
/// credential is not asked to be renewed for it.
#[test]
fn a_retry_after_is_the_least_a_runner_waits_and_it_asks_for_no_renewal() {
    let root = TempRoot::new();
    let mut config = offline_config(&root, &root.dir("storage"), "pod-1");
    config.timing.retry_min = Duration::from_millis(500);
    config.timing.retry_max = Duration::from_secs(30);
    fs::write(&config.credential_file, "token\n").unwrap();
    let mut link = Link::new(&config);
    assert!(link.client().is_some());

    let asked = Some(Duration::from_secs(5));
    let (shortest, longest) =
        spread_of(|| backoff::retry_wait(&config.timing, 1, asked, &mut backoff::random_unit));
    assert!(shortest >= Duration::from_secs(5), "{shortest:?}");
    assert!(longest <= Duration::from_millis(7500), "{longest:?}");
    assert_ne!(shortest, longest, "the wait does not spread");

    let before = Instant::now();
    link.failed(&store_unavailable(Some(5)), &config.timing);
    let wait = link.next_attempt - before;
    assert!(
        wait >= Duration::from_secs(5) && wait < Duration::from_millis(7550),
        "{wait:?}"
    );
    assert!(link.client.is_some(), "the credential stays");
    assert!(!link.renewal_wanted, "no renewal is asked for");

    // A later failure goes on with the series: once its base is above the
    // asked delay, the base leads.
    let (shortest, _) =
        spread_of(|| backoff::retry_wait(&config.timing, 8, asked, &mut backoff::random_unit));
    assert!(shortest >= Duration::from_secs(15), "{shortest:?}");
}

/// A runner of the previous release decodes the `503` of a store failure
/// with the same code as any other: as a failed request. It backs off, keeps
/// its credential and asks for no renewal; the header only lengthens the
/// wait.
#[tokio::test]
async fn a_503_with_a_retry_after_is_a_failed_request_for_the_runner_client() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let root = TempRoot::new();
    let mut config = offline_config(&root, &root.dir("storage"), "pod-1");
    config.timing.retry_min = Duration::from_millis(500);
    config.timing.retry_max = Duration::from_secs(30);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let mut with_header = true;
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let mut buffer = vec![0u8; 65536];
            let _ = socket.read(&mut buffer).await;
            let body = r#"{"code":"store_unavailable","message":"the task store cannot be read"}"#;
            let header = if with_header {
                "retry-after: 5\r\n"
            } else {
                ""
            };
            with_header = false;
            let reply = format!(
                "HTTP/1.1 503 Service Unavailable\r\ncontent-type: application/json\r\n{header}content-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(reply.as_bytes()).await;
        }
    });
    config.control_plane = format!("http://{address}");
    fs::write(&config.credential_file, "token\n").unwrap();
    let mut link = Link::new(&config);
    let client = link.client().unwrap();

    // With the header: at least what it asks for.
    let error = client.launch_spec().await.unwrap_err();
    assert!(
        matches!(&error, ClientError::Degraded { code, .. } if code == "store_unavailable"),
        "{error:?}"
    );
    let before = Instant::now();
    link.failed(&error, &config.timing);
    assert!(link.next_attempt - before >= Duration::from_secs(5));
    assert!(link.client.is_some() && !link.renewal_wanted);

    // Without it, as an older server answers: the normal spread backoff.
    link.failures = 0;
    let error = client.launch_spec().await.unwrap_err();
    assert!(
        matches!(
            &error,
            ClientError::Degraded {
                retry_after: None,
                ..
            }
        ),
        "{error:?}"
    );
    let before = Instant::now();
    link.failed(&error, &config.timing);
    let wait = link.next_attempt - before;
    assert!(
        wait >= Duration::from_millis(250) && wait < Duration::from_millis(550),
        "{wait:?}"
    );
    assert!(link.client.is_some() && !link.renewal_wanted);
}

/// The material backoff waits at least what a `503` asks for, as the link
/// does.
#[tokio::test]
async fn a_material_that_gets_a_retry_after_is_retried_no_sooner() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let root = TempRoot::new();
    let storage = root.dir("storage");
    let mut fixture = resumed(&root, &storage, None);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let mut buffer = vec![0u8; 65536];
            let _ = socket.read(&mut buffer).await;
            let body = r#"{"code":"store_unavailable","message":"the task store cannot be read"}"#;
            let reply = format!(
                "HTTP/1.1 503 Service Unavailable\r\ncontent-type: application/json\r\nretry-after: 5\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(reply.as_bytes()).await;
        }
    });
    fixture.session.link.base_url = format!("http://{address}");
    fs::write(&fixture.session.link.credential_file, "token").unwrap();

    let before = tokio::time::Instant::now();
    fixture
        .session
        .receive_materials(vec![crate::materials::MaterialAnnouncement {
            material_id: "mat-1".to_string(),
            manifest_digest: "digest".to_string(),
            file_count: 1,
            total_bytes: 1,
        }])
        .await;

    let retry_at = fixture.session.material_retry_at.expect("backed off");
    assert!(retry_at - before >= Duration::from_secs(5));
    assert!(fixture.session.materials_deferred());
}

// ---------------------------------------------------------------------------
// Usage limits (R8)
// ---------------------------------------------------------------------------

/// A report of `claude-code`'s five-hour limit at `utilization`.
fn usage_report(utilization: f64) -> HarnessUsageReport {
    harness_usage_report("claude-code", utilization)
}

/// A report of `harness`'s five-hour limit at `utilization`.
fn harness_usage_report(harness: &str, utilization: f64) -> HarnessUsageReport {
    HarnessUsageReport {
        harness: harness.to_string(),
        observed_at: Utc::now(),
        limits: vec![UsageLimit {
            window: "5h".to_string(),
            utilization,
            resets_at: Utc::now() + chrono::Duration::hours(4),
            status: None,
        }],
    }
}

/// A one-step task whose step reports two usage reports, one after the
/// other, and completes.
fn reporting(root: &TempRoot) -> Fixture {
    let agent = Agent::new(
        vec![Reply::Reports(
            vec![usage_report(0.1), usage_report(0.2)],
            "done",
        )],
        Reply::Label("done"),
    );
    Fixture::start(root, &spec(ONE_STEP, "claude-code"), agent)
}

/// The harness and utilization of each report waiting in the session.
fn waiting_usage(session: &Session) -> Vec<(String, f64)> {
    session
        .usage
        .waiting()
        .into_iter()
        .map(|report| (report.harness, report.limits[0].utilization))
        .collect()
}

/// Waits until the session's usage forwarder can start a send, and starts
/// it with the session's sender.
async fn forward_usage(session: &mut Session) -> Option<JoinHandle<()>> {
    tokio::time::timeout(PATIENCE, session.usage.ready())
        .await
        .expect("a report waits and no send is on its way");
    let sender = session.usage_sender();
    session.usage.forward(sender)
}

/// A control plane double for usage reports: it records the utilization of
/// every report it receives, in order. A holding one holds its answer to the
/// first report until `release` is opened; a refusing one refuses them all.
#[derive(Default)]
struct UsageControlPlane {
    received: Mutex<Vec<f64>>,
    arrived: Notify,
    release: Notify,
    holds_first: bool,
    refuses: bool,
}

impl UsageControlPlane {
    fn holding() -> Arc<Self> {
        Arc::new(Self {
            holds_first: true,
            ..Self::default()
        })
    }

    fn refusing() -> Arc<Self> {
        Arc::new(Self {
            refuses: true,
            ..Self::default()
        })
    }

    fn received(&self) -> Vec<f64> {
        self.received.lock().unwrap().clone()
    }
}

/// The double behind an `Arc`, so a send can outlive the test's borrow.
struct UsageControlPlaneSender(Arc<UsageControlPlane>);

impl usage::UsageSender for UsageControlPlaneSender {
    fn send(&self, report: HarnessUsageReport) -> usage::UsageSend {
        let plane = Arc::clone(&self.0);
        Box::pin(async move {
            let first = {
                let mut received = plane.received.lock().unwrap();
                received.push(report.limits[0].utilization);
                received.len() == 1
            };
            plane.arrived.notify_one();
            if first && plane.holds_first {
                plane.release.notified().await;
            }
            if plane.refuses {
                return Err(crate::api::ClientError::Unavailable(
                    "the control plane is not there".to_string(),
                ));
            }
            Ok(())
        })
    }
}

/// The fixture's session sending its usage reports to `plane`, with the
/// reporter its engine was given.
fn usage_session<'a>(
    fixture: &'a mut Fixture,
    plane: &Arc<UsageControlPlane>,
) -> (&'a mut Session, Arc<dyn UsageReporter>) {
    let reporter = fixture
        .agent
        .usage
        .lock()
        .unwrap()
        .clone()
        .expect("the session's usage reporter");
    let session = &mut fixture.session;
    session.usage_sender = Some(Arc::new(UsageControlPlaneSender(Arc::clone(plane))));
    (session, reporter)
}

/// Waits until `send` ended.
async fn sent(send: Option<JoinHandle<()>>) {
    tokio::time::timeout(PATIENCE, send.expect("a send under way"))
        .await
        .expect("the send ends")
        .expect("the send does not panic");
}

/// Covers AE3. The usage limits a step reports leave the control loop
/// once, the latest only, in a task of their own. A control plane that
/// refuses them costs the step nothing and leaves the link's backoff as it
/// was: the report is dropped, not retried.
#[tokio::test]
async fn only_the_latest_usage_report_is_sent_once_and_a_failure_leaves_the_link_alone() {
    let root = TempRoot::new();
    let mut fixture = reporting(&root);
    let plane = UsageControlPlane::refusing();

    assert_eq!(fixture.begin().await, None);
    fixture.settled().await;
    assert_eq!(fixture.status(), ExecutionStatus::Completed);

    let (session, _) = usage_session(&mut fixture, &plane);
    let (failures, next_attempt) = (session.link.failures, session.link.next_attempt);
    assert_eq!(
        waiting_usage(session),
        [("claude-code".to_string(), 0.2)],
        "only the latest waits"
    );

    sent(forward_usage(session).await).await;

    assert_eq!(plane.received(), vec![0.2], "one attempt to send it");
    assert!(
        session.usage.waiting().is_empty(),
        "nothing is left to send again"
    );
    let sender = session.usage_sender();
    assert!(session.usage.forward(sender).is_none(), "no retry");
    assert_eq!(session.link.failures, failures);
    assert_eq!(session.link.next_attempt, next_attempt);
}

/// Without a credential there is no client: the report is dropped and the
/// link is left as it was.
#[tokio::test]
async fn without_a_client_the_usage_report_is_dropped() {
    let root = TempRoot::new();
    let mut fixture = reporting(&root);

    assert_eq!(fixture.begin().await, None);
    fixture.settled().await;
    assert_eq!(fixture.status(), ExecutionStatus::Completed);

    let session = &mut fixture.session;
    let (failures, next_attempt) = (session.link.failures, session.link.next_attempt);
    assert!(
        forward_usage(session).await.is_none(),
        "no client to send with"
    );
    assert!(session.usage.waiting().is_empty());
    assert_eq!(session.link.failures, failures);
    assert_eq!(session.link.next_attempt, next_attempt);
}

/// A newer usage report waits while an older one is still on its way, and
/// goes out only after it: the control plane, which keeps whichever report
/// came last, ends with the newer one.
#[tokio::test]
async fn a_newer_usage_report_waits_for_the_send_under_way_and_arrives_last() {
    let root = TempRoot::new();
    let mut fixture = reporting(&root);
    let plane = UsageControlPlane::holding();

    assert_eq!(fixture.begin().await, None);
    fixture.settled().await;
    let (session, reporter) = usage_session(&mut fixture, &plane);

    let first = forward_usage(session).await;
    assert!(first.is_some(), "the first send starts");
    tokio::time::timeout(PATIENCE, plane.arrived.notified())
        .await
        .expect("the first report reaches the control plane");
    assert_eq!(plane.received(), vec![0.2]);

    reporter.report(usage_report(0.3));
    let sender = session.usage_sender();
    assert!(
        session.usage.forward(sender).is_none(),
        "no second send while the first is on its way"
    );
    assert_eq!(
        waiting_usage(session),
        [("claude-code".to_string(), 0.3)],
        "the newer report waits"
    );

    plane.release.notify_one();
    sent(first).await;
    sent(forward_usage(session).await).await;

    assert_eq!(
        plane.received(),
        vec![0.2, 0.3],
        "the newer one arrives last"
    );
}

/// Reports of two harnesses made before a send both reach the control
/// plane, one after the other; two reports of one harness are merged, so
/// only the newer goes out.
#[tokio::test]
async fn the_latest_report_of_each_harness_reaches_the_control_plane() {
    let root = TempRoot::new();
    let mut fixture = reporting(&root);
    let plane = UsageControlPlane::holding();

    assert_eq!(fixture.begin().await, None);
    fixture.settled().await;
    let (session, reporter) = usage_session(&mut fixture, &plane);
    reporter.report(harness_usage_report("codex", 0.5));
    reporter.report(usage_report(0.6));
    assert_eq!(
        waiting_usage(session),
        [("claude-code".to_string(), 0.6), ("codex".to_string(), 0.5)]
    );

    plane.release.notify_one();
    sent(forward_usage(session).await).await;
    sent(forward_usage(session).await).await;

    assert_eq!(plane.received(), vec![0.6, 0.5]);
    assert!(session.usage.waiting().is_empty());
}

// ---------------------------------------------------------------------------
// What the snapshot says
// ---------------------------------------------------------------------------

const WORKSPACES: &str = r#"
schema: v2
name: shown-task
version: 1
globals:
  workspaces:
    code:
      primary: true
      base_branch: main
    docs:
      base_branch: main
states:
  open_pr:
    action:
      type: agent
      message: Open the PR.
    variables:
      - { name: pr_url, description: What the step reports as pr_url. }
    choices:
      done:
        set:
          workspace:
            code:
              pr_url: "{{ context.pr_url }}"
        next: completed
  completed:
    description: Done.
terminal_states:
  completed: completed
"#;

fn git(dir: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn origin_repository(root: &TempRoot, name: &str) -> PathBuf {
    let dir = root.dir(name);
    git(&dir, &["init", "-q"]);
    fs::write(dir.join("a.txt"), "1\n2\n3\n").unwrap();
    git(&dir, &["add", "a.txt"]);
    git(&dir, &["commit", "-q", "-m", "first"]);
    dir
}

fn git_repository(name: &str, origin: &Path) -> TaskRepository {
    let mut repository = TaskRepository::new(
        name,
        TaskRepositorySource::Git(Box::new(GitIdentity {
            repository: None,
            remote_url: origin.display().to_string(),
            commit: String::new(),
            git_ref: Some("main".to_string()),
            ref_origin: None,
            credential: None,
        })),
    );
    repository.branch = Some("main".to_string());
    repository
}

fn two_repository_spec(root: &TempRoot, yaml: &str) -> TaskLaunchSpec {
    let mut spec = spec(yaml, "claude-code");
    spec.workspace = TaskWorkspace {
        repositories: vec![
            git_repository("code", &origin_repository(root, "code-origin")),
            git_repository("docs", &origin_repository(root, "docs-origin")),
        ],
    };
    spec.digest = spec.compute_digest();
    spec
}

/// Two agent steps on a task with two workspaces.
const WORKSPACES_TWO_STEPS: &str = r#"
schema: v2
name: shown-task-steps
version: 1
globals:
  workspaces:
    code:
      primary: true
      base_branch: main
    docs:
      base_branch: main
states:
  one:
    action:
      type: agent
      message: First.
    choices:
      done:
        next: two
  two:
    action:
      type: agent
      message: Second.
    choices:
      done:
        next: completed
  completed:
    description: Done.
terminal_states:
  completed: completed
"#;

#[tokio::test]
async fn the_snapshot_carries_the_workspaces_with_the_pull_request_the_exit_set() {
    let root = TempRoot::new();
    let agent = Agent::new(
        vec![Reply::Variables(
            "done",
            json!({"pr_url": "https://git.example/pr/42"}),
        )],
        Reply::Fail,
    );
    let spec = two_repository_spec(&root, WORKSPACES);
    let mut fixture = Fixture::start(&root, &spec, agent);
    fixture.begin().await;
    fixture.settled().await;
    fixture.readings_settled().await;

    let workspaces = fixture.snapshot().workspaces;

    let names: Vec<_> = workspaces.iter().map(|w| w.name.as_str()).collect();
    assert_eq!(names, ["code", "docs"]);
    assert_eq!(
        workspaces[0].pr_url.as_deref(),
        Some("https://git.example/pr/42")
    );
    assert_eq!(workspaces[1].pr_url, None);
    assert_eq!(workspaces[0].branch.as_deref(), Some("main"));
    assert_eq!(workspaces[0].base_branch.as_deref(), Some("main"));
}

/// The clone starts clean on `main`; the step leaves a branch and two changed
/// lines in it (an untracked file does not count).
fn leave_work_in_the_clone(root: &TempRoot) {
    let code = TaskStorage::new(&root.0.join("storage")).repository_dir("code");
    git(&code, &["checkout", "-q", "-b", "feat/x"]);
    fs::write(code.join("a.txt"), "1\n2\n3\n4\n5\n").unwrap();
    fs::write(code.join("untracked.txt"), "new\n").unwrap();
}

fn assert_clean_on_main(header: &crate::domain::WorkspaceHeader) {
    assert_eq!(header.branch.as_deref(), Some("main"));
    assert_eq!((header.added, header.removed), (Some(0), Some(0)));
}

fn assert_left_by_the_step(header: &crate::domain::WorkspaceHeader) {
    assert_eq!(header.branch.as_deref(), Some("feat/x"));
    assert_eq!(header.base_branch.as_deref(), Some("main"));
    assert_eq!((header.added, header.removed), (Some(2), Some(0)));
}

#[tokio::test]
async fn a_transition_between_two_steps_refreshes_the_workspaces() {
    let root = TempRoot::new();
    let first = Arc::new(Notify::new());
    let agent = Agent::new(vec![Reply::After(Arc::clone(&first), "done")], Reply::Hang);
    let spec = two_repository_spec(&root, WORKSPACES_TWO_STEPS);
    let mut fixture = Fixture::start(&root, &spec, agent);
    fixture.begin().await;
    fixture.readings_settled().await;
    assert_clean_on_main(&fixture.snapshot().workspaces[0]);

    leave_work_in_the_clone(&root);
    fixture
        .drive_until_a_reading_lands(|| first.notify_one())
        .await;

    // The first signal may come from a reading that began before the step
    // left its work, so wait for the reading that sees the transition.
    let session = &mut fixture.session;
    wait_for("the reading after the transition", || {
        session
            .snapshot(None, false)
            .expect("a snapshot")
            .workspaces[0]
            .branch
            .as_deref()
            == Some("feat/x")
    })
    .await;

    // The second step still runs: only the transition asked for the reading.
    assert!(fixture.session.pass_active());
    assert_left_by_the_step(&fixture.snapshot().workspaces[0]);
}

#[tokio::test]
async fn a_snapshot_alone_does_not_read_git() {
    let root = TempRoot::new();
    let spec = two_repository_spec(&root, WORKSPACES);
    let mut fixture = Fixture::start(&root, &spec, Agent::new(vec![], Reply::Hang));
    fixture.begin().await;
    fixture.readings_settled().await;
    let code = TaskStorage::new(&root.0.join("storage")).repository_dir("code");
    fs::write(code.join("a.txt"), "changed\n").unwrap();

    let first = fixture.snapshot().workspaces.remove(0);
    let second = fixture.snapshot().workspaces.remove(0);

    assert_eq!(first, second);
    assert_eq!((first.added, first.removed), (Some(0), Some(0)));
}

#[tokio::test]
async fn a_failed_git_read_keeps_the_last_workspace_state() {
    let root = TempRoot::new();
    let agent = Agent::new(vec![Reply::Label("done")], Reply::Fail);
    let spec = two_repository_spec(&root, WORKSPACES);
    let mut fixture = Fixture::start(&root, &spec, agent);
    let code = TaskStorage::new(&root.0.join("storage")).repository_dir("code");
    fs::remove_dir_all(&code).unwrap();
    fixture.begin().await;
    fixture.settled().await;
    fixture.readings_settled().await;

    let header = fixture.snapshot().workspaces.remove(0);

    assert_eq!(header.branch.as_deref(), Some("main"));
    assert_eq!(header.added, None);
}

#[tokio::test]
async fn a_local_folder_workspace_shows_its_path_and_nothing_else() {
    let root = TempRoot::new();
    let folder = root.dir("notes");
    let mut spec = spec(WORKSPACES, "claude-code");
    spec.workspace = TaskWorkspace::single(TaskRepository::new(
        "notes",
        TaskRepositorySource::Local {
            path: folder.display().to_string(),
        },
    ));
    spec.digest = spec.compute_digest();
    let mut fixture = Fixture::start(&root, &spec, Agent::new(vec![], Reply::Hang));
    fixture.begin().await;

    let header = fixture.snapshot().workspaces.remove(0);

    assert_eq!(header.name, "notes");
    assert_eq!(header.repo, folder.display().to_string());
    assert_eq!(header.branch, None);
    assert_eq!(header.base_branch, None);
    assert_eq!((header.added, header.removed), (None, None));
    assert_eq!(header.pr_url, None);
}

// ---------------------------------------------------------------------------
// Base-image contract (R22)
// ---------------------------------------------------------------------------

/// A base image without `git` stops the runner before any work: the problem
/// says so, nothing is cloned and no execution exists.
#[tokio::test]
async fn a_base_image_without_git_fails_before_any_work() {
    let root = TempRoot::new();
    let storage = root.dir("storage");
    let spec = spec(ONE_STEP, "claude-code");
    let plane = SpecPlane::serving(Some(serde_json::to_value(&spec).unwrap()));
    let mut config = pinned_config(&root, &storage, &spec.digest);
    // Every basic tool but git, as empty programs: none of them is run.
    config.contract.path = Some(
        harness_path(
            &root,
            &["cat", "cp", "env", "grep", "ls", "mkdir", "mv", "rm", "sed"],
        )
        .into_os_string(),
    );

    let exit = run_on(&plane, config).await;

    let RunnerExit::Problem(problem) = exit else {
        panic!("a problem: {exit:?}");
    };
    assert_eq!(problem.code, PROBLEM_BASE_IMAGE);
    assert!(
        problem.message.contains("git is not on PATH"),
        "{}",
        problem.message
    );
    assert!(
        !problem.message.contains("basic tools"),
        "{}",
        problem.message
    );
    let storage = TaskStorage::new(&storage);
    assert!(!storage.workspace_dir().exists(), "nothing was cloned");
    assert!(
        storage.marker().unwrap().is_none(),
        "nothing was initialized"
    );
    assert!(storage.store().list_execution_ids().unwrap().is_empty());
}

// ---------------------------------------------------------------------------
// The `start` scripts of components (KTD11)
// ---------------------------------------------------------------------------

/// The mounted directory of the component `name` with only `script`.
fn component_mount(root: &TempRoot, name: &str, script: &str) -> PathBuf {
    let mount = root.dir(name);
    let digest = <sha2::Sha256 as sha2::Digest>::digest(script);
    let manifest = narsor_protocol::controller::ComponentStartManifest {
        component: name.to_string(),
        script: Some(digest.iter().map(|byte| format!("{byte:02x}")).collect()),
        files: Default::default(),
    };
    let manifest = serde_json::to_vec(&manifest).unwrap();
    std::fs::write(mount.join(component_start::MANIFEST_FILE), manifest).unwrap();
    std::fs::write(mount.join(component_start::SCRIPT_FILE), script).unwrap();
    mount
}

/// A script that fails stops the task before any work. The problem names the
/// component, shows the end of the output, and says what to do: an image
/// older than the active version can lack a tool the script needs.
#[tokio::test]
async fn a_failed_start_script_stops_the_task_before_its_clone_and_names_the_component() {
    for (image_outdated, advice) in [
        (true, "narsor-cli task refresh-env task-1"),
        (false, "restore the previous version"),
    ] {
        let root = TempRoot::new();
        let storage = root.dir("storage");
        let spec = spec(ONE_STEP, "claude-code");
        let plane = SpecPlane::serving(Some(serde_json::to_value(&spec).unwrap()));
        let script = "echo 'glab: not found' >&2\nexit 127\n";
        let config = RunnerConfig {
            component_start: vec![component_mount(&root, "glab", script)],
            image_outdated,
            ..pinned_config(&root, &storage, &spec.digest)
        };

        let exit = run_on(&plane, config).await;

        let RunnerExit::Problem(problem) = exit else {
            panic!("a problem: {exit:?}");
        };
        assert_eq!(problem.code, PROBLEM_COMPONENT_START);
        for text in ["component 'glab'", "glab: not found", advice] {
            assert!(problem.message.contains(text), "{}", problem.message);
        }
        let storage = TaskStorage::new(&storage);
        assert!(!storage.workspace_dir().exists(), "nothing was cloned");
        assert!(storage.store().list_execution_ids().unwrap().is_empty());
    }
}

#[tokio::test]
async fn a_read_only_runner_runs_no_start_script() {
    let root = TempRoot::new();
    let ran = root.0.join("ran");
    let script = format!("touch '{}'\n", ran.display());
    let config = RunnerConfig {
        component_start: vec![component_mount(&root, "glab", &script)],
        read_only: true,
        ..offline_config(&root, &root.dir("storage"), "reader-1")
    };

    let exit = run(config, |_| panic!("no environment is applied"))
        .await
        .expect("the reader ends");

    assert!(
        matches!(exit, RunnerExit::Problem(problem) if problem.code == PROBLEM_READER_UNAVAILABLE)
    );
    assert!(!ran.exists());
}

// ---------------------------------------------------------------------------
// The launch spec, fetched on the first start (R5, KTD3)
// ---------------------------------------------------------------------------

/// A control plane that serves one launch spec to the runner (or, with
/// `None`, is unreachable) and counts the fetches.
struct SpecPlane {
    spec: Option<Value>,
    fetches: std::sync::atomic::AtomicUsize,
}

impl SpecPlane {
    fn serving(spec: Option<Value>) -> Arc<Self> {
        Arc::new(Self {
            spec,
            fetches: Default::default(),
        })
    }

    fn fetches(&self) -> usize {
        self.fetches.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// A runner link that fetches the spec from this control plane.
    fn link(self: &Arc<Self>, config: &RunnerConfig) -> Link {
        Link {
            spec_source: Some(Arc::clone(self) as Arc<dyn LaunchSpecSource>),
            ..Link::new(config)
        }
    }
}

impl LaunchSpecSource for SpecPlane {
    fn launch_spec(&self) -> LaunchSpecFetch {
        self.fetches
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let answer = self
            .spec
            .clone()
            .ok_or_else(|| ClientError::Unavailable("connection refused".into()));
        Box::pin(async move { answer })
    }
}

/// A runner configuration whose controller passed `digest`.
fn pinned_config(root: &TempRoot, storage: &Path, digest: &str) -> RunnerConfig {
    RunnerConfig {
        launch_digest: Some(digest.to_string()),
        ..offline_config(root, storage, "pod-1")
    }
}

/// [`run`] of a working runner whose launch spec `plane` serves.
async fn run_on(plane: &Arc<SpecPlane>, config: RunnerConfig) -> RunnerExit {
    let link = plane.link(&config);
    work(config, link, |_| panic!("no environment is applied"))
        .await
        .expect("the runner ends")
}

/// A served spec is taken only when it recomputes to the digest the
/// controller passed; its own `digest` field proves nothing.
#[tokio::test]
async fn a_fetched_spec_is_accepted_only_with_the_pinned_digest() {
    let honest = spec(ONE_STEP, "claude-code");
    let mut tampered = honest.clone();
    tampered.inputs = json!({"injected": true});
    let other = spec(ONE_STEP, "codex");
    let cases = [
        ("the pinned spec", &honest, true),
        (
            "a body changed under the same digest field",
            &tampered,
            false,
        ),
        ("another task's spec", &other, false),
    ];
    for (name, served, accepted) in cases {
        let root = TempRoot::new();
        let storage = TaskStorage::new(root.dir("storage"));
        let plane = SpecPlane::serving(Some(serde_json::to_value(served).unwrap()));
        let config = pinned_config(&root, storage.root(), &honest.digest);

        let loaded = load_spec(&config, &storage, &mut plane.link(&config)).await;

        match loaded {
            Ok(loaded) => assert!(accepted && loaded.spec == honest, "{name}"),
            Err(RunnerError::LaunchSpec(problem)) => {
                assert!(!accepted, "{name}: {problem}");
                assert!(problem.contains(&honest.digest), "{name}: {problem}");
            }
            Err(error) => panic!("{name}: {error}"),
        }
        assert_eq!(plane.fetches(), 1, "{name}");
    }
}

/// A new task's spec as the control plane serves it: the definition the
/// server sealed, with the environment the controller pinned.
fn controller_spec(harness: &str) -> TaskLaunchSpec {
    let definition = spec(ONE_STEP, harness).into_controller_spec();
    definition.with_environment(ResolvedEnvironment::harness_only(harness))
}

/// A spec whose environment the controller assembled is taken only with
/// the environment identity the controller passed: the definition digest
/// does not cover the environment, so one that merely matches its own
/// identity proves nothing.
#[tokio::test]
async fn a_controller_spec_is_accepted_only_with_both_pinned_digests() {
    let honest = controller_spec("claude-code");
    let identity = honest.pinned_environment().unwrap().identity.clone();
    // The same definition with another environment that is consistent in
    // itself: what a server that was taken over could serve.
    let swapped = honest
        .clone()
        .with_environment(ResolvedEnvironment::harness_only("codex"));
    assert!(swapped.digest_is_valid());
    let mut unassembled = honest.clone();
    unassembled.environment = None;
    let cases = [
        ("both digests", &honest, Some(identity.as_str()), true),
        (
            "another environment",
            &swapped,
            Some(identity.as_str()),
            false,
        ),
        ("no environment digest", &honest, None, false),
        (
            "no environment",
            &unassembled,
            Some(identity.as_str()),
            false,
        ),
    ];
    for (name, served, environment_digest, accepted) in cases {
        let root = TempRoot::new();
        let storage = TaskStorage::new(root.dir("storage"));
        let plane = SpecPlane::serving(Some(serde_json::to_value(served).unwrap()));
        let config = RunnerConfig {
            environment_digest: environment_digest.map(str::to_string),
            ..pinned_config(&root, storage.root(), &honest.digest)
        };

        let loaded = load_spec(&config, &storage, &mut plane.link(&config)).await;

        match loaded {
            Ok(loaded) => assert!(accepted && loaded.spec == honest, "{name}"),
            Err(RunnerError::LaunchSpec(problem)) => assert!(!accepted, "{name}: {problem}"),
            Err(error) => panic!("{name}: {error}"),
        }
    }

    // The swapped environment stops the runner before anything exists.
    let root = TempRoot::new();
    let storage = root.dir("storage");
    let plane = SpecPlane::serving(Some(serde_json::to_value(&swapped).unwrap()));
    let config = RunnerConfig {
        environment_digest: Some(identity),
        ..pinned_config(&root, &storage, &honest.digest)
    };
    let exit = run_on(&plane, config).await;
    let RunnerExit::Problem(problem) = exit else {
        panic!("a problem: {exit:?}");
    };
    assert_eq!(problem.code, PROBLEM_LAUNCH_SPEC);
    assert!(TaskStorage::new(&storage).marker().unwrap().is_none());
}

/// A spec the runner refuses stops it with a problem before anything is
/// initialized: no copy on the storage, no marker, no clone.
#[tokio::test]
async fn a_spec_with_another_digest_is_reported_and_initializes_nothing() {
    let root = TempRoot::new();
    let storage = root.dir("storage");
    let served = spec(ONE_STEP, "codex");
    let plane = SpecPlane::serving(Some(serde_json::to_value(&served).unwrap()));
    let pinned = spec(ONE_STEP, "claude-code").digest;
    let config = pinned_config(&root, &storage, &pinned);

    let exit = run_on(&plane, config).await;

    let RunnerExit::Problem(problem) = exit else {
        panic!("a problem: {exit:?}");
    };
    assert_eq!(problem.code, PROBLEM_LAUNCH_SPEC);
    let storage = TaskStorage::new(&storage);
    assert!(storage.marker().unwrap().is_none());
    assert!(storage
        .store()
        .load_task_launch_spec(&TaskId::parse("task-1").unwrap())
        .unwrap()
        .is_none());
}

/// Covers R14: a spec of the stored-only version (a task created before the
/// legacy workflow form was removed) is refused whether it is served for a
/// first start or read from the storage on a resume: the runner reports a
/// launch spec problem that asks to archive the task and create it again,
/// and starts nothing.
#[tokio::test]
async fn a_stored_only_spec_version_is_reported_and_never_started() {
    let mut stored_only = spec(ONE_STEP, "claude-code");
    stored_only.version = narsor_protocol::launch::STORED_ONLY_LAUNCH_SPEC_VERSION;
    stored_only.digest = stored_only.compute_digest();
    for resumed in [false, true] {
        let root = TempRoot::new();
        let storage = if resumed {
            initialized(&root, &stored_only)
        } else {
            TaskStorage::new(root.dir("storage"))
        };
        let plane = SpecPlane::serving(Some(serde_json::to_value(&stored_only).unwrap()));

        let exit = run_on(
            &plane,
            pinned_config(&root, storage.root(), &stored_only.digest),
        )
        .await;

        let RunnerExit::Problem(problem) = exit else {
            panic!("resumed {resumed}: a problem: {exit:?}");
        };
        assert_eq!(problem.code, PROBLEM_LAUNCH_SPEC);
        assert!(
            problem
                .message
                .contains("archive the task and create it again"),
            "{}",
            problem.message
        );
        let marker = storage.marker().unwrap();
        if resumed {
            assert_eq!(marker.unwrap().launch_digest, stored_only.digest);
            assert_eq!(stored_copy(&storage), stored_only);
            assert!(
                storage.store().list_execution_ids().unwrap().is_empty(),
                "no execution started"
            );
        } else {
            assert!(marker.is_none(), "nothing initialized");
        }
    }
}

/// A restarted runner works from the storage's copy: the control plane is
/// not asked again.
#[tokio::test]
async fn a_restart_on_initialized_storage_fetches_nothing() {
    let root = TempRoot::new();
    let spec = spec(ONE_STEP, "claude-code");
    let fixture = Fixture::start(&root, &spec, Agent::new(vec![], Reply::Hang));
    let storage = fixture.session.storage.clone();
    let plane = SpecPlane::serving(Some(serde_json::to_value(&spec).unwrap()));
    let config = pinned_config(&root, storage.root(), &spec.digest);

    let loaded = load_spec(&config, &storage, &mut plane.link(&config))
        .await
        .expect("the storage's copy");

    assert_eq!(loaded.spec, spec);
    assert_eq!(plane.fetches(), 0);
}

// ---------------------------------------------------------------------------
// A refreshed environment on initialized storage
// ---------------------------------------------------------------------------

/// A storage a first start initialized for `spec`.
fn initialized(root: &TempRoot, spec: &TaskLaunchSpec) -> TaskStorage {
    let storage = TaskStorage::new(root.dir("storage"));
    storage.prepare().expect("prepare the storage");
    initialize(
        &storage,
        &storage.store(),
        &TaskId::parse("task-1").unwrap(),
        spec,
        None,
        &MountedSecrets::new(None),
        &super::GitClone::local_remotes_for_tests(),
    )
    .expect("initialize the storage");
    storage
}

/// The spec of [`ONE_STEP`] on another harness — an environment-only
/// refresh of `spec(ONE_STEP, "claude-code")` — with `change` applied and
/// the digest recomputed.
fn refreshed(change: impl FnOnce(&mut TaskLaunchSpec)) -> TaskLaunchSpec {
    let mut spec = spec(ONE_STEP, "codex");
    change(&mut spec);
    spec.digest = spec.compute_digest();
    spec
}

/// Loads the spec `plane` serves under `pinned` and initializes the storage
/// with it, as a working runner does.
async fn load_and_initialize(
    root: &TempRoot,
    storage: &TaskStorage,
    plane: &Arc<SpecPlane>,
    pinned: &str,
) -> Result<(TaskLaunchSpec, Initialization), RunnerError> {
    let config = pinned_config(root, storage.root(), pinned);
    let loaded = load_spec(&config, storage, &mut plane.link(&config)).await?;
    let initialization = initialize(
        storage,
        &storage.store(),
        &config.task_id,
        &loaded.spec,
        loaded.replacement.as_ref(),
        &MountedSecrets::new(None),
        &super::GitClone::local_remotes_for_tests(),
    )?;
    Ok((loaded.spec, initialization))
}

fn stored_copy(storage: &TaskStorage) -> TaskLaunchSpec {
    storage
        .store()
        .load_task_launch_spec(&TaskId::parse("task-1").unwrap())
        .unwrap()
        .expect("the storage's copy")
}

/// A spec whose only change is the environment replaces the storage's copy
/// and the marker's digest; the next start under the new pin works from the
/// storage again without asking the control plane.
#[tokio::test]
async fn a_refreshed_environment_replaces_the_storage_copy_once() {
    let root = TempRoot::new();
    let old = spec(ONE_STEP, "claude-code");
    let storage = initialized(&root, &old);
    let before = storage.marker().unwrap().expect("the marker");
    let new = refreshed(|_| {});
    let plane = SpecPlane::serving(Some(serde_json::to_value(&new).unwrap()));

    let (loaded, initialization) = load_and_initialize(&root, &storage, &plane, &new.digest)
        .await
        .expect("the refreshed spec is accepted");

    assert_eq!(loaded, new);
    assert_eq!(initialization, Initialization::Resumed);
    assert_eq!(stored_copy(&storage), new);
    let marker = storage.marker().unwrap().expect("the marker");
    assert_eq!(marker.launch_digest, new.digest);
    assert_eq!(marker.task_id, before.task_id);
    assert_eq!(marker.workspace_commit, before.workspace_commit);

    let config = pinned_config(&root, storage.root(), &new.digest);
    let again = load_spec(&config, &storage, &mut plane.link(&config))
        .await
        .expect("the storage's copy");
    assert_eq!(again.spec, new);
    assert!(again.replacement.is_none());
    assert_eq!(plane.fetches(), 1, "the restart did not fetch again");
}

/// The marker is written before the copy: a runner that died between the
/// two leaves a moved marker beside the old copy, and the next start
/// replaces the copy and goes on. The marker may be at the new launch, or
/// at an earlier refresh the owner refreshed again before a restart
/// succeeded; either way the task and workspace commit are kept.
#[tokio::test]
async fn a_replacement_interrupted_after_the_marker_is_finished_by_the_next_start() {
    let earlier = spec(ONE_STEP, "gemini");
    let new = refreshed(|_| {});
    for (name, moved_to) in [
        ("the new launch", new.digest.clone()),
        ("an earlier refresh", earlier.digest.clone()),
    ] {
        let root = TempRoot::new();
        let old = spec(ONE_STEP, "claude-code");
        let storage = initialized(&root, &old);
        let before = storage.marker().unwrap().expect("the marker");
        storage.write_marker(&before.for_launch(&moved_to)).unwrap();
        let plane = SpecPlane::serving(Some(serde_json::to_value(&new).unwrap()));

        let (loaded, _) = load_and_initialize(&root, &storage, &plane, &new.digest)
            .await
            .unwrap_or_else(|error| panic!("{name}: the replacement is finished: {error}"));

        assert_eq!(loaded, new, "{name}");
        assert_eq!(stored_copy(&storage), new, "{name}");
        let marker = storage.marker().unwrap().unwrap();
        assert_eq!(marker.launch_digest, new.digest, "{name}");
        assert_eq!(marker.task_id, before.task_id, "{name}");
        assert_eq!(marker.workspace_commit, before.workspace_commit, "{name}");
        assert_eq!(marker.initialized_at, before.initialized_at, "{name}");
    }
}

/// Only an environment change replaces the copy: a served spec that misses
/// the pin, carries a forged environment identity or changes anything the
/// task was created with is refused, and the storage keeps its copy and
/// marker.
#[tokio::test]
async fn a_served_spec_that_is_not_an_environment_refresh_leaves_the_storage_alone() {
    let mut forged = refreshed(|_| {});
    forged.environment.as_mut().unwrap().harness = "claude-code".to_string();
    forged.digest = forged.compute_digest();
    let immutable_changes: Vec<(&str, TaskLaunchSpec)> = vec![
        (
            "workflow version",
            refreshed(|spec| spec.workflow_version += 1),
        ),
        (
            "definition",
            refreshed(|spec| spec.definition = Some(json!({"changed": true}))),
        ),
        (
            "inputs",
            refreshed(|spec| spec.inputs = json!({"injected": true})),
        ),
        (
            "workspace",
            refreshed(|spec| {
                spec.workspace = TaskWorkspace::single(TaskRepository::new(
                    "demo",
                    TaskRepositorySource::Local {
                        path: "/elsewhere".to_string(),
                    },
                ))
            }),
        ),
        (
            "resources",
            refreshed(|spec| spec.resources = Some(ResourceProfile::new(2000, 2048))),
        ),
        (
            "title",
            refreshed(|spec| spec.title = Some("Another task".to_string())),
        ),
        (
            "ticket",
            refreshed(|spec| spec.ticket = Some("NAR-1".to_string())),
        ),
    ];
    let mut cases: Vec<(&str, TaskLaunchSpec, String, &str)> = vec![
        (
            "not the pinned spec",
            refreshed(|_| {}),
            spec(ONE_STEP, "gemini").digest,
            "the control plane served",
        ),
        (
            "a forged environment identity",
            forged.clone(),
            forged.digest.clone(),
            "environment identity",
        ),
    ];
    for (name, served) in immutable_changes {
        let pinned = served.digest.clone();
        cases.push((name, served, pinned, "the storage's copy"));
    }
    for (name, served, pinned, words) in cases {
        let root = TempRoot::new();
        let old = spec(ONE_STEP, "claude-code");
        let storage = initialized(&root, &old);
        let plane = SpecPlane::serving(Some(serde_json::to_value(&served).unwrap()));

        let exit = run_on(&plane, pinned_config(&root, storage.root(), &pinned)).await;

        let RunnerExit::Problem(problem) = exit else {
            panic!("{name}: a problem: {exit:?}");
        };
        assert_eq!(problem.code, PROBLEM_LAUNCH_SPEC, "{name}");
        assert!(
            problem.message.contains(words),
            "{name}: {}",
            problem.message
        );
        assert_eq!(stored_copy(&storage), old, "{name}");
        assert_eq!(
            storage.marker().unwrap().unwrap().launch_digest,
            old.digest,
            "{name}"
        );
    }
}

/// A control plane that does not answer is asked again with backoff until
/// the problem deadline; then the runner ends with a problem, not a crash.
#[tokio::test]
async fn an_unreachable_control_plane_is_retried_then_reported() {
    let root = TempRoot::new();
    let storage = root.dir("storage");
    let plane = SpecPlane::serving(None);
    let mut config = pinned_config(&root, &storage, "sha256:pinned");
    config.timing.problem_report_deadline = Duration::from_millis(200);

    let exit = run_on(&plane, config).await;

    let RunnerExit::Problem(problem) = exit else {
        panic!("a problem: {exit:?}");
    };
    assert_eq!(problem.code, PROBLEM_LAUNCH_SPEC);
    assert!(plane.fetches() > 1, "retried: {}", plane.fetches());
}

/// The workspace clone is the task's first git operation, so it runs in the
/// task's environment: the private HOME with the file-delivered SSH key and
/// the `env`-delivered tokens are applied before it. Here the clone fails,
/// and the environment had already been applied when it did.
#[tokio::test]
async fn the_task_environment_is_applied_before_the_workspace_is_cloned() {
    let root = TempRoot::new();
    let storage = root.dir("storage");
    let mut served = spec(WORKSPACES_TWO_STEPS, "claude-code");
    served.workspace = TaskWorkspace {
        repositories: vec![
            git_repository("code", &root.0.join("no-code-origin")),
            git_repository("docs", &root.0.join("no-docs-origin")),
        ],
    };
    served.digest = served.compute_digest();
    let plane = SpecPlane::serving(Some(serde_json::to_value(&served).unwrap()));
    let config = pinned_config(&root, &storage, &served.digest);
    let link = plane.link(&config);
    let mut home_at_apply = None;

    let exit = work(config, link, |environment| {
        home_at_apply = environment
            .variables()
            .find(|(name, _)| *name == "HOME")
            .map(|(_, value)| value.to_string());
    })
    .await
    .expect("the runner ends");

    let RunnerExit::Problem(problem) = exit else {
        panic!("a problem: {exit:?}");
    };
    assert_eq!(problem.code, PROBLEM_INITIALIZATION, "{}", problem.message);
    assert!(problem.message.contains("clone"), "{}", problem.message);
    let private_home = TaskStorage::new(&storage).home_dir().display().to_string();
    assert_eq!(home_at_apply, Some(private_home));
}

/// What a runner that cannot work reports waits for the owner as a problem
/// named by its code.
#[test]
fn a_problem_waits_for_the_owner_under_its_code() {
    let problem = RunnerProblem {
        code: PROBLEM_BASE_IMAGE.to_string(),
        message: "git is not on PATH".to_string(),
    };
    let items = snapshot::attention_items(None, Some(&problem), Utc::now());
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].kind, AttentionKind::Problem);
    assert_eq!(items[0].waiting_id, PROBLEM_BASE_IMAGE);
}

// ---------------------------------------------------------------------------
// Operator commands (U3)
// ---------------------------------------------------------------------------

/// An agent step that allows overrides.
const OVERRIDABLE: &str = r#"
schema: v2
name: agent-task
version: 1
states:
  think:
    action:
      type: agent
      message: Think about it.
    choices:
      done: { next: completed }
  completed:
    description: Done.
terminal_states: { completed: completed }
"#;

/// A runner whose agent hangs in its first call, with the call under way.
async fn hanging(root: &TempRoot, yaml: &str) -> Fixture {
    let agent = Agent::new(vec![Reply::Hang], Reply::Label("done"));
    let mut fixture = Fixture::start(root, &spec(yaml, "claude-code"), agent);
    fixture.begin().await;
    fixture.agent_called(1).await;
    fixture
}

#[tokio::test]
async fn an_interrupted_step_is_dropped_and_restarted_with_the_owners_note() {
    let root = TempRoot::new();
    let mut fixture = hanging(&root, OVERRIDABLE).await;

    // A restart while the step runs is refused by the Engine's own claim.
    let early = fixture.rejected("restart-early", restart(None, None)).await;
    assert!(early.contains("interrupt it first"), "{early}");

    fixture
        .applied("interrupt-1", OperatorCommand::Interrupt)
        .await;
    assert_eq!(fixture.status(), ExecutionStatus::Unknown);
    assert!(!fixture.session.pass_active(), "the pass is dropped");
    assert_eq!(interruptions(&fixture.events()), 1);

    // Nothing is running any more, so a second interrupt has nothing to cut.
    let again = fixture
        .rejected("interrupt-2", OperatorCommand::Interrupt)
        .await;
    assert!(again.contains("nothing to interrupt"), "{again}");

    fixture
        .applied("restart-1", restart(Some("Mind the edge cases."), None))
        .await;
    fixture.settled().await;
    assert_eq!(fixture.status(), ExecutionStatus::Completed);
    let calls = fixture.agent.calls();
    assert_eq!(calls.len(), 2);
    assert!(!calls[0].prompt.contains("Operator recovery note:"));
    assert!(
        calls[1].prompt.contains("Operator recovery note:")
            && calls[1].prompt.contains("Mind the edge cases."),
        "only the restarted attempt got the note: {}",
        calls[1].prompt
    );
}

/// A stop cuts the pass like an interrupt does, but having nothing to cut is
/// not an error: the task is pausing and ends in `Stopped` either way.
#[tokio::test]
async fn a_stop_drops_the_pass_and_finding_none_is_not_an_error() {
    let root = TempRoot::new();
    let mut fixture = hanging(&root, OVERRIDABLE).await;

    fixture.applied("stop-1", OperatorCommand::StopStep).await;
    assert!(!fixture.session.pass_active(), "the pass is dropped");
    // A step cut mid-pass is the unknown outcome a restart of the step
    // recovers; the task itself is `Paused` once the runner stops.
    assert_eq!(
        fixture.status(),
        ExecutionStatus::Unknown,
        "a stop leaves the cut step unknown, never failed"
    );

    // No pass is left: nothing to cut, and still a success.
    fixture.applied("stop-2", OperatorCommand::StopStep).await;
    assert!(!fixture.session.pass_active());
}

/// A command delivered again after its acknowledgement was lost is
/// answered from the verdict on storage, not carried out twice.
#[tokio::test]
async fn a_redelivered_command_is_never_carried_out_twice() {
    let root = TempRoot::new();
    let mut fixture = hanging(&root, OVERRIDABLE).await;

    let first = fixture
        .command("interrupt-1", OperatorCommand::Interrupt)
        .await;
    let again = fixture
        .command("interrupt-1", OperatorCommand::Interrupt)
        .await;

    // Carried out again, an interrupt would find nothing to cut and be
    // rejected: the verdict is the first one's.
    assert!(first.applied, "{first:?}");
    assert_eq!(again, first);
    assert_eq!(interruptions(&fixture.events()), 1);
}

/// A command a runner began but never settled (it died) is refused when it
/// comes again, not carried out a second time.
#[tokio::test]
async fn a_command_begun_by_a_runner_that_died_is_refused() {
    let root = TempRoot::new();
    let mut fixture = hanging(&root, OVERRIDABLE).await;
    fixture
        .session
        .storage
        .begin_command("interrupt-1")
        .unwrap();

    let detail = fixture
        .rejected("interrupt-1", OperatorCommand::Interrupt)
        .await;

    assert!(detail.contains("runner stopped"), "{detail}");
    assert!(fixture.session.pass_active(), "the step was not touched");
    assert_eq!(fixture.status(), ExecutionStatus::Running);
}

#[tokio::test]
async fn a_restart_naming_a_failure_the_task_has_moved_on_from_is_rejected_with_the_reason() {
    let root = TempRoot::new();
    let mut fixture = hanging(&root, OVERRIDABLE).await;
    fixture
        .applied("interrupt-1", OperatorCommand::Interrupt)
        .await;
    let events_before = fixture.events().len();

    let detail = fixture
        .rejected(
            "restart-1",
            restart(Some("again"), Some("failure-of-another-time")),
        )
        .await;

    assert!(detail.contains("failure-of-another-time"), "{detail}");
    assert_eq!(
        fixture.status(),
        ExecutionStatus::Unknown,
        "the execution was not touched"
    );
    assert_eq!(fixture.events().len(), events_before);
}

#[tokio::test]
async fn an_override_transition_is_taken_under_the_claim_and_audited_with_its_reason() {
    let root = TempRoot::new();
    let mut fixture = hanging(&root, OVERRIDABLE).await;
    let transition = |reason: &str| OperatorCommand::Transition {
        target: "completed".to_string(),
        forced: true,
        reason: Some(reason.to_string()),
    };

    // While the agent step runs, no transition can be taken.
    let busy = fixture
        .rejected("transition-early", transition("early"))
        .await;
    assert!(busy.contains("interrupt it first"), "{busy}");
    assert_eq!(fixture.status(), ExecutionStatus::Running);

    fixture
        .applied("interrupt-1", OperatorCommand::Interrupt)
        .await;
    fixture
        .applied("transition-1", transition("the ticket was closed upstream"))
        .await;

    assert_eq!(fixture.status(), ExecutionStatus::Completed);
    // The execution's own log records the override with its reason and
    // the owner who asked, under the override provider.
    assert!(fixture.events().iter().any(|data| matches!(
        data,
        EventData::DecisionMade { provider, reasoning: Some(reasoning), .. }
            if provider == "human_override"
                && reasoning.contains("the ticket was closed upstream")
                && reasoning.contains(OWNER)
    )));
}

/// The same step with a single `exit`.
const UNIFIED_AGENT: &str = r#"
schema: v2
name: unified-agent
version: 1
states:
  think:
    action:
      type: agent
      message: Think about it.
    exit: { next: completed }
  completed: {}
terminal_states: { completed: completed }
"#;

fn forced_into_completed(reason: Option<&str>) -> OperatorCommand {
    OperatorCommand::Transition {
        target: "completed".to_string(),
        forced: true,
        reason: reason.map(str::to_string),
    }
}

#[tokio::test]
async fn a_unified_workflow_allows_a_forced_transition_with_a_reason() {
    let root = TempRoot::new();
    let mut fixture = hanging(&root, UNIFIED_AGENT).await;
    fixture
        .applied("interrupt-1", OperatorCommand::Interrupt)
        .await;

    fixture
        .applied(
            "transition-1",
            forced_into_completed(Some("the work moved elsewhere")),
        )
        .await;

    assert_eq!(fixture.status(), ExecutionStatus::Completed);
    assert!(fixture.events().iter().any(|data| matches!(
        data,
        EventData::DecisionMade { provider, reasoning: Some(reasoning), .. }
            if provider == "human_override"
                && reasoning.contains("the work moved elsewhere")
                && reasoning.contains(OWNER)
    )));
}

/// A chosen step needs no declared transition, no override consent and no
/// reason, and it opens a finished workflow again.
#[tokio::test]
async fn a_chosen_step_reopens_a_finished_workflow_and_carries_the_note() {
    let root = TempRoot::new();
    let mut fixture = hanging(&root, UNIFIED_AGENT).await;
    fixture.applied("stop-1", OperatorCommand::StopStep).await;
    fixture
        .applied(
            "transition-1",
            forced_into_completed(Some("the work moved elsewhere")),
        )
        .await;
    assert_eq!(fixture.status(), ExecutionStatus::Completed);
    assert!(fixture.execution().completed_at.is_some());

    let select = |target: &str, note: Option<&str>| OperatorCommand::SelectStep {
        target: target.to_string(),
        note: note.map(str::to_string),
    };
    let unknown = fixture
        .rejected("select-0", select("no-such-step", None))
        .await;
    assert!(unknown.contains("no state"), "{unknown}");
    assert_eq!(fixture.status(), ExecutionStatus::Completed);

    fixture
        .applied("select-1", select("think", Some("Start from the tests.")))
        .await;

    assert_eq!(fixture.status(), ExecutionStatus::Running);
    assert!(fixture.session.pass_active(), "the step runs again");
    assert!(
        fixture.execution().completed_at.is_none(),
        "a reopened workflow is not completed"
    );

    // The step runs again with the owner's note in its prompt.
    fixture.agent_called(2).await;
    let calls = fixture.agent.calls();
    assert!(
        calls[1].prompt.contains("Start from the tests."),
        "the note reaches the step: {}",
        calls[1].prompt
    );
}

/// The owner chooses a step only for a runner that has no pass: one that
/// is running a step must be stopped first. A choice that arrives late —
/// the runner went on before it could read it — says which step runs.
#[tokio::test]
async fn a_step_cannot_be_chosen_while_a_pass_is_active() {
    let root = TempRoot::new();
    let mut fixture = hanging(&root, UNIFIED_AGENT).await;
    assert!(fixture.session.pass_active());

    let busy = fixture
        .rejected(
            "select-busy",
            OperatorCommand::SelectStep {
                target: "think".to_string(),
                note: Some("Not now.".to_string()),
            },
        )
        .await;

    assert!(
        busy.contains("step 'think' is already running")
            && busy.contains("stop the task and choose the step again"),
        "{busy}"
    );
    assert!(fixture.session.pass_active(), "the pass was left alone");
    assert_eq!(fixture.agent.calls().len(), 1, "nothing was started");
}

#[tokio::test]
async fn a_forced_transition_without_a_reason_is_refused() {
    for yaml in [UNIFIED_AGENT, OVERRIDABLE] {
        let root = TempRoot::new();
        let mut fixture = hanging(&root, yaml).await;
        fixture
            .applied("interrupt-1", OperatorCommand::Interrupt)
            .await;

        fixture
            .rejected("transition-1", forced_into_completed(None))
            .await;

        assert_eq!(fixture.status(), ExecutionStatus::Unknown);
    }
}

const AGENT_THEN_AGENT: &str = r#"
schema: v2
name: agent-then-agent
version: 1
states:
  think:
    action:
      type: agent
      message: Think about it.
    choices:
      done: { next: next }
  next:
    action:
      type: agent
      message: Next.
    choices:
      done: { next: completed }
  completed:
    description: Done.
terminal_states: { completed: completed }
"#;

#[tokio::test]
async fn a_declared_transition_carries_on_from_the_state_it_leads_to() {
    let root = TempRoot::new();
    let mut fixture = hanging(&root, AGENT_THEN_AGENT).await;
    fixture
        .applied("interrupt-1", OperatorCommand::Interrupt)
        .await;

    // Not an exit of `think`, and no override: refused by the runner,
    // whatever the control plane let through.
    fixture
        .rejected(
            "transition-bad",
            OperatorCommand::Transition {
                target: "completed".to_string(),
                forced: false,
                reason: None,
            },
        )
        .await;
    assert_eq!(fixture.status(), ExecutionStatus::Unknown);

    fixture
        .applied(
            "transition-1",
            OperatorCommand::Transition {
                target: "next".to_string(),
                forced: false,
                reason: None,
            },
        )
        .await;
    fixture.settled().await;

    assert_eq!(fixture.status(), ExecutionStatus::Completed);
    let prompts: Vec<String> = fixture
        .agent
        .calls()
        .into_iter()
        .map(|call| call.prompt)
        .collect();
    assert_eq!(prompts.len(), 2, "{prompts:?}");
    assert!(prompts[1].starts_with("Next."), "{prompts:?}");
    assert!(fixture.events().iter().any(|data| matches!(
        data,
        EventData::DecisionMade { provider, .. } if provider == "human"
    )));
}

// ---------------------------------------------------------------------------
// The conductor in the runner (U5)
// ---------------------------------------------------------------------------

/// A conductor's reply with a proposal.
fn diagnosis() -> Value {
    json!({
        "decision": "diagnose",
        "confidence": "high",
        "rationale": "the step exits with 3 on its first run",
        "message": "The build failed.",
        "diagnosis": "the step exited with 3",
        "proposals": [
            {"kind": "retry", "summary": "Run the build again", "text": "run it again"}
        ],
    })
}

/// A runner on a fresh storage whose one step fails first, with `conductor`
/// and harness programs `programs` on its `PATH`.
fn failing_first(
    root: &TempRoot,
    harness: &str,
    conductor: Arc<Conductor>,
    programs: &[&str],
) -> Fixture {
    let path = harness_path(root, programs);
    Fixture::new(
        root,
        &root.dir("storage"),
        "pod-1",
        &spec(ONE_STEP, harness),
        Agent::new(vec![Reply::Fail], Reply::Label("done")),
        conductor,
        &path,
    )
}

/// A failed step with a conductor: it is diagnosed, the failed step waits
/// for the owner with the diagnosis and its proposals, and confirming the
/// proposal restarts the step and clears the wait.
#[tokio::test]
async fn a_failed_step_is_diagnosed_and_its_confirmed_proposal_restarts_it() {
    let root = TempRoot::new();
    let conductor = Conductor::answering(&[("diagnose", diagnosis())]);
    let mut fixture = failing_first(&root, "claude-code", conductor, &["claude"]);
    fixture.begin().await;
    fixture.settled().await;
    assert_eq!(fixture.status(), ExecutionStatus::Failed);

    let view = {
        let fixture = &fixture;
        let mut view = None;
        wait_for("the diagnosis", || {
            let read = fixture.conductor_view();
            let ready = read.failure.is_some() && !read.proposals.is_empty();
            view = Some(read);
            ready
        })
        .await;
        view.unwrap()
    };
    assert!(view.available, "{view:?}");
    assert_eq!(view.harness.as_deref(), Some("claude-code"));
    let failure = view.failure.as_ref().unwrap();
    assert!(failure.reason.contains("exited with 3"), "{failure:?}");
    let proposal = view.proposals[0].clone();
    assert_eq!(proposal.state, ProposalState::Pending);
    assert_eq!(proposal.in_reply_to, None, "it came with the diagnosis");

    // The failed step waits, named by the key a restart of it names; the
    // diagnosis' proposal is part of it, not a second wait.
    let key = crate::engine::step_failure(&fixture.execution())
        .unwrap()
        .expect("the failure is recorded")
        .key()
        .to_string();
    let snapshot = fixture.snapshot();
    assert_eq!(snapshot.attention.len(), 1, "{:?}", snapshot.attention);
    assert_eq!(snapshot.attention[0].kind, AttentionKind::FailedStep);
    assert_eq!(snapshot.attention[0].waiting_id, key);
    assert_eq!(snapshot.attention[0].state_id.as_deref(), Some("work"));
    assert!(snapshot.conductor_available);
    assert_eq!(snapshot.conductor_unavailable_reason, None);

    fixture
        .applied(
            "confirm-1",
            OperatorCommand::ConfirmProposal {
                proposal_id: proposal.proposal_id.clone(),
            },
        )
        .await;
    fixture.settled().await;
    assert_eq!(fixture.status(), ExecutionStatus::Completed);
    assert!(fixture.attention_kinds().is_empty());
    assert_eq!(
        fixture.conductor_view().proposals[0].state,
        ProposalState::Executed
    );

    // Settled once: confirming it again is refused, with the reason.
    let again = fixture
        .rejected(
            "confirm-2",
            OperatorCommand::ConfirmProposal {
                proposal_id: proposal.proposal_id,
            },
        )
        .await;
    assert!(again.contains("already settled"), "{again}");
}

/// A runner whose harness cannot run here has no conductor and says why: a
/// failed step goes to the owner as it is, without a diagnosis, and a
/// restart naming its key carries it on.
#[tokio::test]
async fn without_a_conductor_a_failed_step_waits_for_the_owner_without_proposals() {
    let root = TempRoot::new();
    let conductor = Conductor::answering(&[("diagnose", diagnosis())]);
    let mut fixture = failing_first(&root, "no-such-harness", conductor, &["claude"]);
    fixture.begin().await;
    fixture.settled().await;

    assert_eq!(fixture.attention_kinds(), vec![AttentionKind::FailedStep]);
    let snapshot = fixture.snapshot();
    assert!(!snapshot.conductor_available);
    assert!(
        snapshot
            .conductor_unavailable_reason
            .as_deref()
            .is_some_and(|reason| reason.contains("no-such-harness")),
        "{:?}",
        snapshot.conductor_unavailable_reason
    );
    let view = fixture.conductor_view();
    assert!(!view.available);
    assert!(view.unavailable_reason.is_some());
    assert!(view.failure.is_none(), "nobody diagnosed it: {view:?}");
    assert!(view.proposals.is_empty());
    assert!(fixture
        .conductor
        .calls_for(ConductorPurpose::DiagnoseFailure)
        .is_empty());

    for (id, command) in [
        (
            "chat-1",
            OperatorCommand::ConductorChat {
                text: "anyone there?".to_string(),
                thread_id: None,
                new_thread: false,
            },
        ),
        (
            "confirm-1",
            OperatorCommand::ConfirmProposal {
                proposal_id: "p".to_string(),
            },
        ),
    ] {
        let detail = fixture.rejected(id, command).await;
        assert!(detail.contains("no conductor"), "{detail}");
    }

    // The owner's own restart, naming the failure the wait names.
    let key = fixture.snapshot().attention[0].waiting_id.clone();
    fixture
        .applied("restart-1", restart(Some("once more"), Some(&key)))
        .await;
    fixture.settled().await;
    assert_eq!(fixture.status(), ExecutionStatus::Completed);
}

/// The owner writes to the conductor while the step runs: the answer is
/// read back, its proposal waits for the owner as a conductor proposal, and
/// rejecting it settles it for good.
#[tokio::test]
async fn a_chat_answer_and_its_proposal_are_read_back_and_a_rejection_settles_it() {
    let root = TempRoot::new();
    let path = harness_path(&root, &["claude"]);
    let conductor = Conductor::answering(&[(
        "reply",
        json!({
            "decision": "reply",
            "confidence": "high",
            "rationale": "it is waiting",
            "message": "The step is still sleeping.",
            "proposals": [{"kind": "abort", "summary": "Cancel the task"}],
        }),
    )]);
    let mut fixture = Fixture::new(
        &root,
        &root.dir("storage"),
        "pod-1",
        &spec(ONE_STEP, "claude-code"),
        Agent::new(vec![], Reply::Hang),
        conductor,
        &path,
    );
    fixture.begin().await;
    fixture.agent_called(1).await;

    fixture
        .applied(
            "chat-1",
            OperatorCommand::ConductorChat {
                text: "  how is it going?  ".to_string(),
                thread_id: None,
                new_thread: false,
            },
        )
        .await;
    let view = {
        let fixture = &fixture;
        let mut view = None;
        wait_for("the answer", || {
            let read = fixture.conductor_view();
            let ready = read.chat.iter().any(|entry| {
                entry.author == ChatAuthor::Conductor && entry.text == "The step is still sleeping."
            }) && !read.proposals.is_empty();
            view = Some(read);
            ready
        })
        .await;
        view.unwrap()
    };
    assert_eq!(view.chat[0].text, "how is it going?", "the text is trimmed");
    assert!(view.unanswered_chat.is_empty(), "{view:?}");
    let proposal = view.proposals[0].clone();
    assert_eq!(proposal.state, ProposalState::Pending);
    assert!(proposal.in_reply_to.is_some(), "it answers the message");

    let waiting: Vec<_> = fixture
        .snapshot()
        .attention
        .into_iter()
        .filter(|item| item.kind == AttentionKind::ConductorProposal)
        .collect();
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0].waiting_id, proposal.proposal_id);

    fixture
        .applied(
            "reject-1",
            OperatorCommand::RejectProposal {
                proposal_id: proposal.proposal_id.clone(),
            },
        )
        .await;
    assert!(fixture.attention_kinds().is_empty());
    assert_eq!(
        fixture.conductor_view().proposals[0].state,
        ProposalState::Rejected
    );

    // A rejected proposal can neither be rejected again nor confirmed.
    for (id, command) in [
        (
            "reject-2",
            OperatorCommand::RejectProposal {
                proposal_id: proposal.proposal_id.clone(),
            },
        ),
        (
            "confirm-1",
            OperatorCommand::ConfirmProposal {
                proposal_id: proposal.proposal_id.clone(),
            },
        ),
    ] {
        fixture.rejected(id, command).await;
    }
    assert_eq!(
        fixture.status(),
        ExecutionStatus::Running,
        "nothing was carried out"
    );
}

/// The owner keeps three conversations with the conductor: a message
/// without a thread goes to the main one, a message that starts a thread
/// goes to it with its answer and is its title, and each thread reads back
/// only its own entries. The threads are listed main first, then the one
/// written in last first. A thread that does not exist cannot be written
/// to, and a taken id cannot start a thread unless its thread is still
/// empty.
#[tokio::test]
async fn chat_threads_keep_their_messages_and_answers_apart() {
    let root = TempRoot::new();
    let path = harness_path(&root, &["claude"]);
    let conductor = Conductor::answering(&[(
        "reply",
        json!({"decision": "reply", "confidence": "high", "message": "Noted."}),
    )]);
    let mut fixture = Fixture::new(
        &root,
        &root.dir("storage"),
        "pod-1",
        &spec(ONE_STEP, "claude-code"),
        Agent::new(vec![], Reply::Hang),
        conductor,
        &path,
    );
    fixture.begin().await;
    fixture.agent_called(1).await;

    let chat =
        |text: &str, thread_id: Option<&str>, new_thread: bool| OperatorCommand::ConductorChat {
            text: text.to_string(),
            thread_id: thread_id.map(str::to_string),
            new_thread,
        };
    let texts = |view: &ConductorView| -> Vec<String> {
        view.chat.iter().map(|entry| entry.text.clone()).collect()
    };
    fixture
        .applied("chat-1", chat("about the plan", None, false))
        .await;
    fixture
        .applied("chat-2", chat("about the docs", Some("older"), true))
        .await;
    {
        let fixture = &fixture;
        wait_for("the answer in the older thread", || {
            texts(&fixture.conductor_view_of(Some("older"))).len() == 2
        })
        .await;
    }
    fixture
        .applied("chat-3", chat("about the tests", Some("side"), true))
        .await;
    {
        let fixture = &fixture;
        wait_for("all answers", || {
            texts(&fixture.conductor_view_of(None)).len() == 2
                && texts(&fixture.conductor_view_of(Some("side"))).len() == 2
        })
        .await;
    }
    fixture
        .applied("chat-4", chat("one more", Some("side"), false))
        .await;
    {
        let fixture = &fixture;
        wait_for("the second answer in the side thread", || {
            texts(&fixture.conductor_view_of(Some("side"))).len() == 4
        })
        .await;
    }

    assert_eq!(
        texts(&fixture.conductor_view_of(None)),
        vec!["about the plan", "Noted."]
    );
    let side = fixture.conductor_view_of(Some("side"));
    assert_eq!(
        texts(&side),
        vec!["about the tests", "Noted.", "one more", "Noted."]
    );
    assert_eq!(
        side.threads
            .iter()
            .map(|thread| (thread.id.as_str(), thread.title.as_str()))
            .collect::<Vec<_>>(),
        vec![
            ("main", ""),
            ("side", "about the tests"),
            ("older", "about the docs")
        ]
    );

    let store = crate::conductor::ConductorStore::new(
        fixture.session.engine.store().paths(),
        &fixture.execution_id(),
    );
    let written = || store.read_chat().expect("read the chat").len();
    let entries_before = written();
    let unknown = fixture
        .rejected("chat-5", chat("hello?", Some("no-such-thread"), false))
        .await;
    assert!(
        unknown.contains("no chat thread 'no-such-thread'"),
        "{unknown}"
    );
    let taken = fixture
        .rejected("chat-6", chat("again?", Some("side"), true))
        .await;
    assert!(
        taken.contains("already has a chat thread 'side'"),
        "{taken}"
    );
    assert_eq!(written(), entries_before);

    fixture
        .applied("chat-7", chat("a new topic", None, true))
        .await;
    let threads = |fixture: &Fixture| -> Vec<(String, String)> {
        fixture
            .conductor_view_of(None)
            .threads
            .iter()
            .map(|thread| (thread.id.clone(), thread.title.clone()))
            .collect()
    };
    {
        let fixture = &fixture;
        wait_for("the runner's own thread", || threads(fixture).len() == 4).await;
    }
    let listed = threads(&fixture);
    let (new_id, new_title) = &listed[1];
    assert_eq!(new_title, "a new topic");
    assert!(
        !["main", "side", "older", ""].contains(&new_id.as_str()),
        "{listed:?}"
    );
    {
        let fixture = &fixture;
        wait_for("the answer in the runner's own thread", || {
            texts(&fixture.conductor_view_of(Some(new_id))).len() == 2
        })
        .await;
    }

    // A start that created its thread but never wrote the message leaves
    // the thread empty: starting it again with the same id finishes it.
    store
        .create_thread_with_id("unfinished")
        .expect("an empty thread");
    fixture
        .applied("chat-8", chat("try again", Some("unfinished"), true))
        .await;
    {
        let fixture = &fixture;
        wait_for("the answer in the finished thread", || {
            texts(&fixture.conductor_view_of(Some("unfinished"))).len() == 2
        })
        .await;
    }
    assert!(threads(&fixture).contains(&("unfinished".to_string(), "try again".to_string())));
}

/// A thread list the runner cannot read costs only the side threads: the
/// owner still writes in the main thread, gets an answer and reads it back.
#[tokio::test]
async fn the_main_chat_works_when_the_thread_list_cannot_be_read() {
    let root = TempRoot::new();
    let path = harness_path(&root, &["claude"]);
    let conductor = Conductor::answering(&[(
        "reply",
        json!({"decision": "reply", "confidence": "high", "message": "Noted."}),
    )]);
    let mut fixture = Fixture::new(
        &root,
        &root.dir("storage"),
        "pod-1",
        &spec(ONE_STEP, "claude-code"),
        Agent::new(vec![], Reply::Hang),
        conductor,
        &path,
    );
    fixture.begin().await;
    fixture.agent_called(1).await;
    let store = crate::conductor::ConductorStore::new(
        fixture.session.engine.store().paths(),
        &fixture.execution_id(),
    );
    fs::create_dir_all(store.dir()).expect("create the conductor's directory");
    fs::write(
        store.dir().join("threads.json"),
        r#"{"version": 99, "threads": []}"#,
    )
    .expect("write a thread list of another version");

    fixture
        .applied(
            "chat-1",
            OperatorCommand::ConductorChat {
                text: "status?".to_string(),
                thread_id: None,
                new_thread: false,
            },
        )
        .await;
    let texts = |view: &ConductorView| -> Vec<String> {
        view.chat.iter().map(|entry| entry.text.clone()).collect()
    };
    {
        let fixture = &fixture;
        wait_for("the answer", || {
            texts(&fixture.conductor_view_of(None)).len() == 2
        })
        .await;
    }

    let view = fixture.conductor_view_of(None);
    assert_eq!(texts(&view), vec!["status?", "Noted."]);
    assert_eq!(
        view.threads
            .iter()
            .map(|thread| thread.id.as_str())
            .collect::<Vec<_>>(),
        vec!["main"]
    );
}

const LABELLESS: &str = r#"
schema: v2
name: labelless-task
version: 1
states:
  work:
    action:
      type: agent
      message: Do the work.
    choices:
      implemented: { next: completed }
  completed:
    description: Done.
terminal_states: { completed: completed }
"#;

/// The conductor completed a step with its own choice of an output; the
/// owner takes it back and the step is a problem again.
#[tokio::test]
async fn a_chosen_output_is_undone_and_the_step_is_a_problem_again() {
    let root = TempRoot::new();
    let path = harness_path(&root, &["claude"]);
    let conductor = Conductor::answering(&[(
        "choose",
        json!({
            "decision": "choose_output",
            "label": "implemented",
            "data": {},
            "variables": {},
            "confidence": "high",
            "rationale": "the agent said it finished three units",
        }),
    )]);
    let mut fixture = Fixture::new(
        &root,
        &root.dir("storage"),
        "pod-1",
        &spec(LABELLESS, "claude-code"),
        Agent::new(vec![], Reply::Labelless("Done: three units.")),
        conductor,
        &path,
    );
    fixture.begin().await;
    {
        let fixture = &fixture;
        wait_for("the conductor's choice", || {
            fixture.status() == ExecutionStatus::Completed
        })
        .await;
    }
    fixture.settled().await;

    let view = fixture.conductor_view();
    assert_eq!(view.decisions.len(), 1, "{view:?}");
    let decision = view.decisions[0].clone();
    assert_eq!(decision.kind, "choose_output");
    assert!(decision.undoable && !decision.undone);

    fixture
        .applied(
            "undo-1",
            OperatorCommand::UndoDecision {
                decision_id: decision.decision_id.clone(),
            },
        )
        .await;
    assert_eq!(fixture.status(), ExecutionStatus::InputNeeded);
    let view = fixture.conductor_view();
    assert!(view.decisions[0].undone && !view.decisions[0].undoable);
    assert!(
        view.chat
            .iter()
            .any(|entry| entry.author == ChatAuthor::Operator
                && entry.text.contains("Undid the conductor's choice")),
        "the undo is in the history: {:?}",
        view.chat
    );
    assert!(fixture.attention_kinds().contains(&AttentionKind::Problem));

    let again = fixture
        .rejected(
            "undo-2",
            OperatorCommand::UndoDecision {
                decision_id: decision.decision_id,
            },
        )
        .await;
    assert!(again.contains("already undone"), "{again}");
}

/// The conductor's harness is no longer chosen per task: a choice an older
/// version kept on the storage is not read, and a `SetConductorHarness`
/// queued before the update is settled without changing anything.
#[tokio::test]
async fn a_per_task_conductor_harness_from_before_is_ignored() {
    let root = TempRoot::new();
    let storage = root.dir("storage");
    // What an older version wrote when the owner chose `opencode`.
    let remembered = storage.join("narsor/conductor.json");
    fs::create_dir_all(remembered.parent().unwrap()).unwrap();
    fs::write(&remembered, r#"{"version":1,"harness":"opencode"}"#).unwrap();
    let path = harness_path(&root, &["claude", "opencode"]);
    let mut fixture = Fixture::new(
        &root,
        &storage,
        "pod-1",
        &spec(ONE_STEP, "claude-code"),
        Agent::new(vec![], Reply::Hang),
        Conductor::silent(),
        &path,
    );
    fixture.begin().await;

    assert_eq!(
        fixture.conductor_view().harness.as_deref(),
        Some("claude-code")
    );
    let detail = fixture
        .rejected(
            "harness-1",
            OperatorCommand::SetConductorHarness {
                harness: "codex".to_string(),
            },
        )
        .await;
    assert!(detail.contains("no longer chosen per task"), "{detail}");
    assert_eq!(
        fixture.conductor_view().harness.as_deref(),
        Some("claude-code")
    );
    assert_eq!(
        fs::read_to_string(&remembered).unwrap(),
        r#"{"version":1,"harness":"opencode"}"#,
        "the old file is neither read nor removed"
    );
}

// ---------------------------------------------------------------------------
// The default harness running tasks follow (U7)
// ---------------------------------------------------------------------------

/// AE3, R16b: a task created on `codex` follows the installation's default
/// from its first action; a change reaches the next action and the
/// conductor, even when the answer that carries it also carries the input
/// that starts that action.
#[tokio::test]
async fn a_running_task_follows_the_default_harness_from_its_next_action() {
    let root = TempRoot::new();
    let path = harness_path(&root, &["claude", "opencode", "codex"]);
    let mut fixture = Fixture::new(
        &root,
        &root.dir("storage"),
        "pod-1",
        &spec(GATED, "codex"),
        Agent::new(
            vec![Reply::Label("done"), Reply::Label("ok")],
            Reply::Label("done"),
        ),
        Conductor::silent(),
        &path,
    );
    // The first answer of the control plane, before any work.
    fixture
        .session
        .follow_default_harness(available("claude-code"));
    fixture.begin().await;
    fixture.settled().await;
    assert_eq!(fixture.agent.harnesses(), vec!["claude-code"; 2]);

    // One answer: the new default first, then the input it carries.
    fixture
        .session
        .follow_default_harness(available("opencode"));
    assert_eq!(
        fixture.answer_gate("answer-1"),
        InputVerdict::Taken { first: true }
    );
    fixture.settled().await;

    assert_eq!(fixture.status(), ExecutionStatus::Completed);
    assert_eq!(
        fixture.agent.harnesses(),
        vec!["claude-code", "claude-code", "opencode"]
    );
    let view = fixture.conductor_view();
    assert!(view.available, "{view:?}");
    assert_eq!(view.harness.as_deref(), Some("opencode"));
    assert_eq!(fixture.session.harness_unavailable, None);
    assert_eq!(
        fixture
            .session
            .storage
            .applied_harness()
            .unwrap()
            .as_deref(),
        Some("opencode")
    );
}

/// The harness a runner switched to is where the next incarnation on the
/// same storage starts, whatever the launch spec says; a storage that never
/// switched starts on the spec's.
#[test]
fn the_next_incarnation_starts_on_the_harness_switched_to() {
    let root = TempRoot::new();
    let spec = spec(ONE_STEP, "codex");
    let storage = TaskStorage::new(root.dir("storage"));
    storage.prepare().unwrap();
    assert_eq!(starting_harness(&storage, &spec), "codex");

    storage.record_applied_harness("opencode").unwrap();
    assert_eq!(starting_harness(&storage, &spec), "opencode");

    // A record that cannot be read leaves the task's own.
    fs::write(storage.bookkeeping_dir().join("harness.json"), "{").unwrap();
    assert_eq!(starting_harness(&storage, &spec), "codex");
}

const THREE_STEPS: &str = r#"
schema: v2
name: three-steps
version: 1
states:
  a:
    action:
      type: agent
      message: First.
    choices:
      done: { next: g1 }
  g1:
    action:
      type: agent
      message: Gate one.
    choices:
      ok: { next: g1_decision }
      rejected: { next: g1_decision }
  g1_decision:
    action:
      type: decision
      by: human
      message: Go on?
    choices:
      ok: { next: b }
      rejected: { next: failed }
  b:
    action:
      type: agent
      message: Second.
    choices:
      done: { next: g2 }
  g2:
    action:
      type: agent
      message: Gate two.
    choices:
      ok: { next: g2_decision }
      rejected: { next: g2_decision }
  g2_decision:
    action:
      type: decision
      by: human
      message: Go on?
    choices:
      ok: { next: c }
      rejected: { next: failed }
  c:
    action:
      type: agent
      message: Third.
    choices:
      done: { next: completed }
  completed:
    description: Done.
  failed:
    description: Rejected.
terminal_states:
  completed: completed
  failed: failed
"#;

/// AE6, R16c: a default the backend does not run, or whose binary is not in
/// the task's environment, leaves the next action on the task's harness;
/// the owner sees why, as information (no problem, no failed step), and the
/// reason goes once a default the task can run comes back.
#[tokio::test]
async fn a_default_the_task_cannot_run_keeps_its_harness_and_says_why() {
    let root = TempRoot::new();
    // Only `claude` is on the runner's PATH.
    let path = harness_path(&root, &["claude"]);
    let gate = Reply::Label("ok");
    let done = Reply::Label("done");
    let mut fixture = Fixture::new(
        &root,
        &root.dir("storage"),
        "pod-1",
        &spec(THREE_STEPS, "claude-code"),
        Agent::new(
            vec![done.clone(), gate.clone(), done, gate],
            Reply::Label("done"),
        ),
        Conductor::silent(),
        &path,
    );
    fixture
        .session
        .follow_default_harness(available("claude-code"));
    fixture.begin().await;
    fixture.settled().await;

    // The backend runs only claude-code: the control plane says so.
    fixture
        .session
        .follow_default_harness(Some(TaskDefaultHarness::Unavailable {
            harness: "opencode".to_string(),
            reason: "the backend runs only claude-code".to_string(),
        }));
    let expected = HarnessUnavailable {
        harness: "opencode".to_string(),
        kept: "claude-code".to_string(),
        reason: "the backend runs only claude-code".to_string(),
    };
    assert_eq!(fixture.session.harness_unavailable, Some(expected.clone()));
    assert!(fixture.session.report_forced, "a snapshot must say so");
    let snapshot = fixture.snapshot();
    assert_eq!(snapshot.default_harness_unavailable, Some(expected));
    assert_eq!(snapshot.problem, None, "it is not a problem");
    assert_eq!(fixture.attention_kinds(), vec![AttentionKind::Question]);
    assert_eq!(
        fixture.session.poll_query(None, 0).harness.as_deref(),
        Some("opencode"),
        "the poll names the default turned down, so it is not handed out again"
    );

    fixture.answer_gate("answer-1");
    fixture.settled().await;

    // The backend runs it now, but the binary is not here.
    fixture
        .session
        .follow_default_harness(available("opencode"));
    let unavailable = fixture.session.harness_unavailable.clone().unwrap();
    assert!(
        unavailable.reason.contains("not on PATH"),
        "{unavailable:?}"
    );
    fixture.answer_gate("answer-2");
    fixture.settled().await;

    assert_eq!(fixture.status(), ExecutionStatus::Completed);
    assert_eq!(
        fixture.agent.harnesses(),
        vec!["claude-code"; 5],
        "no step failed or switched"
    );

    // Back to a default the task runs: the reason goes.
    fixture
        .session
        .follow_default_harness(available("claude-code"));
    assert_eq!(fixture.session.harness_unavailable, None);
}

/// A runner that starts on a harness it cannot run has no conductor; once
/// the control plane names one it can, the conductor works.
#[tokio::test]
async fn the_conductor_comes_up_once_the_default_is_a_harness_the_task_can_run() {
    let root = TempRoot::new();
    let path = harness_path(&root, &["claude"]);
    let conductor = Conductor::answering(&[(
        "reply",
        json!({"decision": "reply", "message": "From claude."}),
    )]);
    let mut fixture = Fixture::new(
        &root,
        &root.dir("storage"),
        "pod-1",
        &spec(ONE_STEP, "opencode"),
        Agent::new(vec![], Reply::Hang),
        conductor,
        &path,
    );
    fixture.begin().await;
    assert!(!fixture.snapshot().conductor_available);

    fixture
        .session
        .follow_default_harness(available("claude-code"));
    assert!(fixture.snapshot().conductor_available);
    fixture
        .applied(
            "chat-1",
            OperatorCommand::ConductorChat {
                text: "hello".to_string(),
                thread_id: None,
                new_thread: false,
            },
        )
        .await;
    {
        let fixture = &fixture;
        wait_for("claude's answer", || {
            fixture
                .conductor_view()
                .chat
                .iter()
                .any(|entry| entry.text == "From claude.")
        })
        .await;
    }
    assert_eq!(
        fixture.conductor_view().harness.as_deref(),
        Some("claude-code")
    );
}

// ---------------------------------------------------------------------------
// The task's title (U10)
// ---------------------------------------------------------------------------

const TITLED: &str = r#"
schema: v2
name: titled-task
version: 1
inputs:
  - name: description
    type: text
    required: true
    description: What to do.
states:
  work:
    action:
      type: agent
      message: Do the work.
    choices:
      done: { next: completed }
  completed:
    description: Done.
terminal_states: { completed: completed }
"#;

fn title_calls(fixture: &Fixture) -> usize {
    fixture
        .events()
        .iter()
        .filter(|data| {
            matches!(
                data,
                EventData::ConductorStarted {
                    purpose: ConductorPurpose::GenerateTitle,
                    ..
                }
            )
        })
        .count()
}

fn titling(root: &TempRoot, spec: &TaskLaunchSpec) -> Fixture {
    let path = harness_path(root, &["claude"]);
    Fixture::new(
        root,
        &root.dir("storage"),
        "pod-1",
        spec,
        Agent::new(vec![], Reply::Hang),
        Conductor::answering(&[(
            "title",
            json!({"decision": "title", "title": "Zmiana API zamowien", "confidence": "high"}),
        )]),
        &path,
    )
}

/// A task without a title is named by the conductor from its description,
/// once; the runner reports the title while the step keeps running.
#[tokio::test]
async fn a_task_without_a_title_is_named_by_the_conductor() {
    let root = TempRoot::new();
    let mut spec = untitled(TITLED, "claude-code");
    spec.inputs = json!({"description": "Przebudowa obslugi zamowien hurtowych"});
    spec.digest = spec.compute_digest();
    let mut fixture = titling(&root, &spec);
    assert_eq!(fixture.snapshot().generated_title, None);
    fixture.begin().await;

    {
        let session = &mut fixture.session;
        let mut titled = false;
        let deadline = tokio::time::Instant::now() + PATIENCE;
        while !titled {
            assert!(tokio::time::Instant::now() < deadline, "no title came");
            titled = session
                .snapshot(None, false)
                .unwrap()
                .generated_title
                .is_some();
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    let snapshot = fixture.snapshot();
    assert_eq!(
        snapshot.generated_title.as_deref(),
        Some("Zmiana API zamowien")
    );
    assert_eq!(snapshot.execution_status, ExecutionStatus::Running);
    assert_eq!(title_calls(&fixture), 1);
    let asked = fixture.conductor.calls_for(ConductorPurpose::GenerateTitle);
    assert!(
        asked[0]
            .request
            .payload
            .to_string()
            .contains("Przebudowa obslugi zamowien hurtowych"),
        "named from the text input: {:?}",
        asked[0].request.payload
    );
}

/// A title the operator typed is never asked for, and never replaced.
#[tokio::test]
async fn a_task_with_an_operator_title_does_not_ask_the_conductor() {
    let root = TempRoot::new();
    let spec = untitled(TITLED, "claude-code")
        .with_labels(Some("NAR-12".to_string()), Some("Moj tytul".to_string()));
    let mut fixture = titling(&root, &spec);
    fixture.begin().await;
    fixture.agent_called(1).await;

    assert_eq!(title_calls(&fixture), 0);
    assert!(fixture
        .conductor
        .calls_for(ConductorPurpose::GenerateTitle)
        .is_empty());
    assert_eq!(fixture.snapshot().generated_title, None);
    assert_eq!(
        fixture.session.engine.task_title().as_deref(),
        Some("Moj tytul")
    );
    assert_eq!(fixture.session.engine.task_ticket(), Some("NAR-12"));
}

// ---------------------------------------------------------------------------
// After a stop: what the next incarnation finds (R8, R13)
// ---------------------------------------------------------------------------

/// A runner that reached `GATED`'s gate and was lost there, without closing
/// its session; the gate it waited at.
async fn lost_at_the_gate(root: &TempRoot, storage: &Path) -> String {
    // No conductor: nothing of it keeps working after the loss.
    let path = harness_path(root, &[]);
    let mut fixture = Fixture::new(
        root,
        storage,
        "pod-1",
        &spec(GATED, "claude-code"),
        Agent::new(vec![Reply::Label("done"), Reply::Label("ok")], Reply::Fail),
        Conductor::silent(),
        &path,
    );
    fixture.begin().await;
    fixture.settled().await;
    fixture
        .session
        .pending_input_id()
        .unwrap()
        .expect("the gate")
}

/// R8: after the resume policy relaunched a lost runner, the task waits at
/// the very gate it waited at before, and nothing ran again.
#[tokio::test]
async fn an_automatic_resume_waits_at_the_same_gate() {
    let root = TempRoot::new();
    let storage = root.dir("storage");
    let gate = lost_at_the_gate(&root, &storage).await;
    let path = harness_path(&root, &["claude"]);
    let agent = Agent::new(vec![], Reply::Fail);
    let mut fixture = Fixture::new(
        &root,
        &storage,
        "pod-2",
        &spec(GATED, "claude-code"),
        agent,
        Conductor::silent(),
        &path,
    );
    fixture.session.link.launch = Some(RunnerLaunchView {
        incarnation: "pod-2".to_string(),
        launch_generation: 2,
        authorized_by: Some(OwnerCommand::Resume),
        authorized_by_actor: Some(CommandActor::Policy),
        resume_message: None,
    });

    assert_eq!(fixture.begin().await, None, "the policy decided");
    fixture.settled().await;

    assert_eq!(
        fixture.session.pending_input_id().unwrap(),
        Some(gate.clone())
    );
    let snapshot = fixture.snapshot();
    assert_eq!(snapshot.pending_input.map(|pending| pending.id), Some(gate));
    assert!(fixture.agent.calls().is_empty(), "nothing ran again");
}

/// R13: the same incarnation started again on a storage left by an
/// unexpected stop has nobody's decision, and changes nothing.
#[tokio::test]
async fn the_same_incarnation_after_an_unexpected_stop_waits_for_a_decision() {
    let root = TempRoot::new();
    let storage = root.dir("storage");
    let gate = lost_at_the_gate(&root, &storage).await;
    let path = harness_path(&root, &["claude"]);
    let mut fixture = Fixture::new(
        &root,
        &storage,
        "pod-1",
        &spec(GATED, "claude-code"),
        Agent::new(vec![], Reply::Fail),
        Conductor::silent(),
        &path,
    );
    fixture.session.link.launch = Some(RunnerLaunchView {
        incarnation: "pod-1".to_string(),
        launch_generation: 1,
        authorized_by: Some(OwnerCommand::Start),
        authorized_by_actor: Some(CommandActor::Owner),
        resume_message: None,
    });

    let exit = fixture.begin().await;

    let Some(RunnerExit::Problem(problem)) = exit else {
        panic!("a problem: {exit:?}");
    };
    assert_eq!(problem.code, PROBLEM_OWNER_DECISION);
    assert!(fixture.session.pass.is_none());
    assert_eq!(fixture.status(), ExecutionStatus::InputNeeded);
    assert_eq!(fixture.session.pending_input_id().unwrap(), Some(gate));
    assert!(
        fixture
            .session
            .storage
            .session()
            .unwrap()
            .unwrap()
            .closed
            .is_none(),
        "the lost session stays open for the next decision"
    );
}

/// A runner on `TWO_STEPS` paused cleanly between its steps; the storage
/// it leaves.
async fn paused_between_steps(root: &TempRoot) -> PathBuf {
    let storage = root.dir("storage");
    // No conductor: nothing of it keeps working after the stop.
    let path = harness_path(root, &[]);
    let gate = Arc::new(Notify::new());
    let mut fixture = Fixture::new(
        root,
        &storage,
        "pod-1",
        &spec(TWO_STEPS, "claude-code"),
        Agent::new(vec![Reply::After(Arc::clone(&gate), "done")], Reply::Fail),
        Conductor::silent(),
        &path,
    );
    fixture.begin().await;
    fixture.agent_called(1).await;
    // The pause directive arrives while the first step runs.
    fixture.session.engine.pause(&fixture.execution_id());
    gate.notify_one();
    fixture.settled().await;
    assert_eq!(fixture.status(), ExecutionStatus::Paused);
    fixture
        .session
        .close_session("paused at a safe point")
        .unwrap();
    storage
}

/// A runner lost between its steps without closing its session, whose
/// execution an earlier recovery attempt had already marked `Unknown`; the
/// storage it leaves.
async fn lost_unknown_between_steps(root: &TempRoot) -> PathBuf {
    let storage = paused_between_steps(root).await;
    let task_storage = TaskStorage::new(&storage);
    let store = task_storage.store();
    let execution_id = store.list_execution_ids().unwrap().remove(0);
    let mut execution = store.load_execution(&execution_id).unwrap();
    execution.status = ExecutionStatus::Unknown;
    store.save_execution(&execution).unwrap();
    task_storage
        .write_session(&SessionRecord::open("pod-1", Some(1)))
        .unwrap();
    storage
}

/// A runner resumed after a pause, with its launch view.
fn resumed(root: &TempRoot, storage: &Path, launch: Option<RunnerLaunchView>) -> Fixture {
    let path = harness_path(root, &["claude"]);
    let mut fixture = Fixture::new(
        root,
        storage,
        "pod-2",
        &spec(TWO_STEPS, "claude-code"),
        Agent::new(vec![], Reply::Label("done")),
        Conductor::silent(),
        &path,
    );
    fixture.session.link.launch = launch;
    fixture
}

fn launch_with_comment(incarnation: &str) -> RunnerLaunchView {
    RunnerLaunchView {
        incarnation: incarnation.to_string(),
        launch_generation: 2,
        authorized_by: Some(OwnerCommand::Resume),
        authorized_by_actor: Some(CommandActor::Owner),
        resume_message: Some(ResumeMessage {
            key: "c-1".to_string(),
            text: "Mind the flaky test.".to_string(),
        }),
    }
}

/// The comment the owner left on the pause reaches the next step once, and
/// the storage remembers it gave it.
#[tokio::test]
async fn the_comment_on_a_pause_reaches_the_next_step_once() {
    let root = TempRoot::new();
    let storage = paused_between_steps(&root).await;
    let mut fixture = resumed(&root, &storage, Some(launch_with_comment("pod-2")));

    assert_eq!(fixture.begin().await, None);
    fixture.settled().await;

    assert_eq!(fixture.status(), ExecutionStatus::Completed);
    let calls = fixture.agent.calls();
    assert_eq!(calls.len(), 1);
    assert!(
        calls[0].prompt.contains("Mind the flaky test."),
        "{}",
        calls[0].prompt
    );
    assert_eq!(
        fixture.session.taken_resume_message_key().as_deref(),
        Some("c-1"),
        "the next poll tells the control plane to drop it"
    );
    assert_eq!(fixture.session.untaken_resume_message().unwrap(), None);
}

/// A runner resumed while the control plane is away does not wait for the
/// comment: the work goes on without it, and nothing marks it as given, so
/// the record keeps it for a later launch.
#[tokio::test]
async fn without_the_control_plane_a_resume_goes_on_without_the_comment() {
    let root = TempRoot::new();
    let storage = paused_between_steps(&root).await;
    let mut fixture = resumed(&root, &storage, None);

    assert_eq!(fixture.begin().await, None);
    fixture.settled().await;

    assert_eq!(fixture.status(), ExecutionStatus::Completed);
    let calls = fixture.agent.calls();
    assert_eq!(calls.len(), 1);
    assert!(!calls[0].prompt.contains("Mind the flaky test."));
    // The launch view arrives later: the comment is still to be given.
    fixture.session.link.launch = Some(launch_with_comment("pod-2"));
    assert_eq!(fixture.session.taken_resume_message_key(), None);
    assert!(fixture.session.untaken_resume_message().unwrap().is_some());
}

/// A resume after an earlier recovery left the execution `Unknown` still
/// recovers it, and the owner's comment rides on the recovery instead of
/// stopping the launch.
#[tokio::test]
async fn a_comment_on_an_unknown_execution_goes_with_its_recovery() {
    let root = TempRoot::new();
    let storage = lost_unknown_between_steps(&root).await;
    let mut fixture = resumed(&root, &storage, Some(launch_with_comment("pod-2")));

    assert_eq!(fixture.begin().await, None);
    fixture.settled().await;

    assert_eq!(fixture.status(), ExecutionStatus::Completed);
    let calls = fixture.agent.calls();
    assert_eq!(calls.len(), 1);
    assert!(
        calls[0].prompt.contains("Mind the flaky test."),
        "{}",
        calls[0].prompt
    );
    assert_eq!(fixture.session.untaken_resume_message().unwrap(), None);
}

fn select_step(target: &str, note: Option<&str>) -> OperatorCommand {
    OperatorCommand::SelectStep {
        target: target.to_string(),
        note: note.map(str::to_string),
    }
}

/// `command`, queued by the owner for the next launch, as the first answer
/// of the control plane carries it.
fn queued(id: &str, command: OperatorCommand) -> DeliveredOperatorCommand {
    DeliveredOperatorCommand {
        command_id: id.to_string(),
        requested_by: OWNER.to_string(),
        command,
    }
}

fn launch_without_comment() -> RunnerLaunchView {
    RunnerLaunchView {
        resume_message: None,
        ..launch_with_comment("pod-2")
    }
}

/// A runner on `TWO_STEPS` stopped by the owner in the middle of its second
/// step, which left the execution `Unknown`; the storage it leaves.
async fn stopped_mid_step(root: &TempRoot) -> PathBuf {
    let storage = paused_between_steps(root).await;
    let store = TaskStorage::new(&storage).store();
    let execution_id = store.list_execution_ids().unwrap().remove(0);
    let mut execution = store.load_execution(&execution_id).unwrap();
    execution.status = ExecutionStatus::Unknown;
    store.save_execution(&execution).unwrap();
    storage
}

/// A runner on `TWO_STEPS` that finished the workflow and closed its
/// session; the storage it leaves.
async fn finished(root: &TempRoot) -> PathBuf {
    let storage = root.dir("storage");
    let mut fixture = Fixture::new(
        root,
        &storage,
        "pod-1",
        &spec(TWO_STEPS, "claude-code"),
        Agent::new(vec![], Reply::Label("done")),
        Conductor::silent(),
        &harness_path(root, &[]),
    );
    fixture.begin().await;
    fixture.settled().await;
    assert_eq!(fixture.status(), ExecutionStatus::Completed);
    fixture.session.close_session("finished").unwrap();
    storage
}

/// The owner stopped the task between its steps and chose the first step
/// with a comment: that step runs first, once, with the comment ahead of
/// the one left on the pause, and the step the task stopped before does not
/// run before it. The next poll delivers the choice again; it is answered
/// from the verdict and moves nothing.
#[tokio::test]
async fn a_step_chosen_after_a_stop_runs_first_with_the_owners_comment() {
    let root = TempRoot::new();
    let storage = paused_between_steps(&root).await;
    let mut fixture = resumed(&root, &storage, Some(launch_with_comment("pod-2")));
    let choice = select_step("one", Some("Use the new API."));
    fixture.session.startup_commands = vec![queued("select-1", choice.clone())];

    assert_eq!(fixture.begin().await, None);
    fixture.settled().await;

    let calls = fixture.agent.calls();
    assert_eq!(calls.len(), 2, "the chosen step, then the one after it");
    let first = &calls[0].prompt;
    assert!(
        first.contains("First.") && !first.contains("Second."),
        "{first}"
    );
    let note = first.find("Use the new API.").expect("the note");
    let comment = first.find("Mind the flaky test.").expect("the comment");
    assert!(note < comment, "the note comes first: {first}");
    assert!(
        !calls[1].prompt.contains("Use the new API.")
            && !calls[1].prompt.contains("Mind the flaky test."),
        "{}",
        calls[1].prompt
    );
    assert_eq!(fixture.session.untaken_resume_message().unwrap(), None);

    fixture.applied("select-1", choice).await;
    assert_eq!(fixture.agent.calls().len(), 2);
    assert_eq!(fixture.status(), ExecutionStatus::Completed);
}

/// A task stopped in the middle of a step (`Unknown`), after a clean stop or
/// an unexpected loss, runs the step the owner chose with the comment.
#[tokio::test]
async fn a_step_chosen_after_a_stop_mid_step_gets_the_owners_comment() {
    for lost in [false, true] {
        let root = TempRoot::new();
        let storage = if lost {
            lost_unknown_between_steps(&root).await
        } else {
            stopped_mid_step(&root).await
        };
        let mut fixture = resumed(&root, &storage, Some(launch_with_comment("pod-2")));
        fixture.session.startup_commands = vec![queued(
            "select-1",
            select_step("one", Some("Use the new API.")),
        )];

        assert_eq!(fixture.begin().await, None);
        fixture.settled().await;

        let calls = fixture.agent.calls();
        assert!(!calls.is_empty(), "lost: {lost}");
        assert!(
            calls[0].prompt.contains("First.") && calls[0].prompt.contains("Use the new API."),
            "lost: {lost}: {}",
            calls[0].prompt
        );
    }
}

/// A finished workflow opens again at the step the owner chose, whose
/// prompt carries the comment.
#[tokio::test]
async fn a_step_chosen_after_the_workflow_finished_gets_the_owners_comment() {
    let root = TempRoot::new();
    let storage = finished(&root).await;
    let mut fixture = resumed(&root, &storage, Some(launch_without_comment()));
    fixture.session.startup_commands = vec![queued(
        "select-1",
        select_step("two", Some("Use the new API.")),
    )];

    assert_eq!(fixture.begin().await, None);
    fixture.settled().await;

    let calls = fixture.agent.calls();
    assert_eq!(calls.len(), 1);
    assert!(
        calls[0].prompt.contains("Second.") && calls[0].prompt.contains("Use the new API."),
        "{}",
        calls[0].prompt
    );
    assert_eq!(fixture.status(), ExecutionStatus::Completed);
}

/// A transition queued for the launch is taken before any step runs: the
/// step the task stopped before never starts.
#[tokio::test]
async fn a_transition_queued_for_the_launch_is_taken_before_any_step_runs() {
    let root = TempRoot::new();
    let storage = paused_between_steps(&root).await;
    let mut fixture = resumed(&root, &storage, Some(launch_without_comment()));
    fixture.session.startup_commands = vec![queued(
        "transition-1",
        OperatorCommand::Transition {
            target: "completed".to_string(),
            forced: false,
            reason: None,
        },
    )];

    assert_eq!(fixture.begin().await, None);
    fixture.settled().await;

    assert!(fixture.agent.calls().is_empty());
    assert_eq!(fixture.status(), ExecutionStatus::Completed);
}

/// A step choice the runner refuses at the launch starts no step: the
/// execution stays where it stopped, and the refusal is recorded for the
/// owner.
#[tokio::test]
async fn a_step_choice_refused_at_the_launch_starts_no_step() {
    let root = TempRoot::new();
    let storage = paused_between_steps(&root).await;
    let mut fixture = resumed(&root, &storage, Some(launch_without_comment()));
    let choice = select_step("no-such-step", Some("Use the new API."));
    fixture.session.startup_commands = vec![queued("select-1", choice.clone())];

    assert_eq!(
        fixture.begin().await,
        Some(RunnerExit::Stopped { clean: true })
    );

    assert!(fixture.agent.calls().is_empty());
    assert!(!fixture.session.pass_active());
    let execution = fixture.execution();
    assert_eq!(execution.status, ExecutionStatus::Paused);
    assert_eq!(execution.current_state.as_deref(), Some("two"));
    let session = fixture.session.storage.session().unwrap().unwrap();
    assert!(
        session.closed.is_some(),
        "the session closes: the task is stopped"
    );
    let reason = fixture.rejected("select-1", choice).await;
    assert!(reason.contains("no state"), "{reason}");
}

/// With the control plane in reach, a refused move still ends the launch,
/// even when the control plane answers `continue` (the task runs at launch,
/// so it takes no safe point): the session stays closed and the stop is
/// reported as a problem.
#[tokio::test]
async fn a_refused_step_choice_stops_the_runner_when_the_control_plane_says_continue() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let root = TempRoot::new();
    let storage = paused_between_steps(&root).await;
    let mut fixture = resumed(&root, &storage, Some(launch_without_comment()));
    let choice = select_step("no-such-step", None);
    fixture.session.startup_commands = vec![queued("select-1", choice)];

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let body = serde_json::to_string(&RunnerSnapshotResponse {
        applied: true,
        directive: RunnerDirective::Continue,
        generation: 1,
        runner_state: narsor_protocol::controller::RunnerState::Running,
        launch: launch_without_comment(),
        default_harness: None,
    })
    .unwrap();
    let address = listener.local_addr().unwrap();
    let requests = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen = Arc::clone(&requests);
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let mut buffer = vec![0u8; 65536];
            let n = socket.read(&mut buffer).await.unwrap_or(0);
            seen.lock()
                .unwrap()
                .push(String::from_utf8_lossy(&buffer[..n]).to_string());
            let reply = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(reply.as_bytes()).await;
        }
    });
    fixture.session.link.base_url = format!("http://{address}");
    fixture.session.timing.problem_report_deadline = Duration::from_secs(5);
    fs::write(&fixture.session.link.credential_file, "token").unwrap();

    let exit = fixture.begin().await;

    assert!(
        matches!(&exit, Some(RunnerExit::Problem(p)) if p.code == PROBLEM_OWNER_DECISION),
        "{exit:?}"
    );
    assert!(!fixture.session.pass_active());
    let session = fixture.session.storage.session().unwrap().unwrap();
    assert!(session.closed.is_some(), "the session stays closed");
    assert!(requests
        .lock()
        .unwrap()
        .iter()
        .any(|r| r.contains("/runner/v1/snapshots")));
}

/// Two step moves queued for one launch with a comment on the pause: the
/// comment goes to the step the last move chose, not to one a later move
/// replaced.
#[tokio::test]
async fn the_comment_on_a_pause_goes_to_the_step_the_last_queued_move_chose() {
    let root = TempRoot::new();
    let storage = paused_between_steps(&root).await;
    let mut fixture = resumed(&root, &storage, Some(launch_with_comment("pod-2")));
    fixture.session.startup_commands = vec![
        queued("select-1", select_step("one", None)),
        queued("select-2", select_step("two", None)),
    ];

    assert_eq!(fixture.begin().await, None);
    fixture.settled().await;

    let calls = fixture.agent.calls();
    assert_eq!(calls.len(), 1);
    assert!(
        calls[0].prompt.contains("Second.") && calls[0].prompt.contains("Mind the flaky test."),
        "{}",
        calls[0].prompt
    );
}

/// A runner lost while the step after its pause ran, without closing its
/// session, after the step's harness reported the session `s-lost`; the
/// storage it leaves.
async fn lost_mid_step(root: &TempRoot) -> PathBuf {
    use crate::engine::timeline_file::{record_session, ReportedSession};

    let storage = paused_between_steps(root).await;
    let task_storage = TaskStorage::new(&storage);
    let store = task_storage.store();
    let execution_id = store.list_execution_ids().unwrap().remove(0);
    let mut execution = store.load_execution(&execution_id).unwrap();
    let state_id = execution.current_state.clone().expect("a current state");
    store
        .event_log(&execution_id)
        .append_next(
            &execution_id,
            EventData::ActionStarted {
                action_execution_id: "lost-attempt".to_string(),
                state_id,
                action_type: "agent".to_string(),
                decision_by: None,
            },
        )
        .unwrap();
    execution.status = ExecutionStatus::Running;
    execution.current_action_execution = Some("lost-attempt".to_string());
    store.save_execution(&execution).unwrap();
    record_session(
        &store,
        &execution_id,
        "lost-attempt",
        ReportedSession {
            harness: "claude-code".to_string(),
            harness_session_id: "s-lost".to_string(),
        },
    )
    .unwrap();
    task_storage
        .write_session(&SessionRecord::open("pod-1", Some(1)))
        .unwrap();
    storage
}

/// A runner that stopped cleanly on a step that failed in the session
/// `s-failed`; the storage it leaves.
async fn failed_in_a_session(root: &TempRoot) -> PathBuf {
    let storage = paused_between_steps(root).await;
    let store = TaskStorage::new(&storage).store();
    let execution_id = store.list_execution_ids().unwrap().remove(0);
    let mut execution = store.load_execution(&execution_id).unwrap();
    let state_id = execution.current_state.clone().expect("a current state");
    execution.status = ExecutionStatus::Failed;
    execution.metadata["engine"]["step_failure"] = json!({
        "state_id": state_id,
        "action_execution_id": "failed-attempt",
        "episode": "failed-attempt",
        "error": "the build broke",
        "side_effect_free": false,
        "harness": "claude-code",
        "harness_session_id": "s-failed",
    });
    store.save_execution(&execution).unwrap();
    storage
}

/// A runner the owner stopped while the step after its pause ran, after the
/// step's harness reported the session `s-lost`: the stop settled the cut
/// attempt (the execution is `Unknown`) and the session closed cleanly at
/// the safe point; the storage it leaves.
async fn stopped_cleanly_mid_step(root: &TempRoot) -> PathBuf {
    let storage = lost_mid_step(root).await;
    let task_storage = TaskStorage::new(&storage);
    let store = task_storage.store();
    let execution_id = store.list_execution_ids().unwrap().remove(0);
    reconcile(&store, &execution_id).unwrap();
    assert_eq!(
        store.load_execution(&execution_id).unwrap().status,
        ExecutionStatus::Unknown
    );
    let mut session = task_storage.session().unwrap().expect("a session");
    session.closed = Some(storage::SessionClose {
        at: Utc::now(),
        reason: "paused at a safe point".to_string(),
    });
    task_storage.write_session(&session).unwrap();
    storage
}

/// The owner stopped the task in the middle of an agent step and then
/// resumed it: the cut step goes on. With a comment it continues in its
/// own session and the comment reaches the agent once; without one the
/// step starts afresh, as any recovery without an owner's message does.
#[tokio::test]
async fn a_resume_after_a_stop_mid_step_continues_the_cut_step() {
    for launch in [launch_with_comment("pod-2"), launch_without_comment()] {
        let commented = launch.resume_message.is_some();
        let root = TempRoot::new();
        let storage = stopped_cleanly_mid_step(&root).await;
        let mut fixture = resumed(&root, &storage, Some(launch));

        assert_eq!(fixture.begin().await, None);
        fixture.settled().await;

        let calls = fixture.agent.calls();
        assert!(!calls.is_empty(), "commented: {commented}: no agent worked");
        assert_eq!(
            calls[0].resume_session.as_deref(),
            commented.then_some("s-lost"),
            "commented: {commented}"
        );
        if commented {
            assert!(
                calls[0].prompt.starts_with("Mind the flaky test."),
                "{}",
                calls[0].prompt
            );
        } else {
            assert!(calls[0].prompt.contains("Second."), "{}", calls[0].prompt);
        }
        assert_eq!(fixture.status(), ExecutionStatus::Completed);
        if commented {
            assert_eq!(
                fixture.session.taken_resume_message_key().as_deref(),
                Some("c-1")
            );
        }
    }
}

/// The owner wrote to the agent after the workload was lost mid-step: the
/// recovery continues the lost attempt's session with the comment, and the
/// next poll says it was taken.
#[tokio::test]
async fn a_comment_after_a_loss_mid_step_continues_its_session() {
    let root = TempRoot::new();
    let storage = lost_mid_step(&root).await;
    let mut fixture = resumed(&root, &storage, Some(launch_with_comment("pod-2")));

    assert_eq!(fixture.begin().await, None);
    fixture.settled().await;

    assert_eq!(fixture.status(), ExecutionStatus::Completed);
    let calls = fixture.agent.calls();
    assert_eq!(calls[0].resume_session.as_deref(), Some("s-lost"));
    assert!(
        calls[0].prompt.starts_with("Mind the flaky test."),
        "{}",
        calls[0].prompt
    );
    assert_eq!(
        fixture.session.taken_resume_message_key().as_deref(),
        Some("c-1")
    );
}

/// An exit command the lost runner already took up is given again to the
/// next launch (issue #278). It is answered from this storage's record and
/// is not a move of this launch, so the step the loss cut is recovered.
/// With a verdict recorded, the answer is that verdict. With only the start
/// recorded, the answer is a rejection, and the launch does not stop as if
/// a move were refused.
#[tokio::test]
async fn a_recorded_exit_command_repeated_at_the_launch_still_recovers_the_cut_step() {
    let transition = OperatorCommand::Transition {
        target: "completed".to_string(),
        forced: false,
        reason: None,
    };
    for verdict_recorded in [true, false] {
        let root = TempRoot::new();
        let storage = lost_mid_step(&root).await;
        let task_storage = TaskStorage::new(&storage);
        task_storage.begin_command("transition-1").unwrap();
        if verdict_recorded {
            task_storage
                .finish_command("transition-1", &CommandVerdict::applied())
                .unwrap();
        }
        let mut fixture = resumed(&root, &storage, Some(launch_without_comment()));
        fixture.session.startup_commands = vec![queued("transition-1", transition.clone())];

        assert_eq!(fixture.begin().await, None, "verdict: {verdict_recorded}");
        fixture.settled().await;

        assert!(
            !fixture.agent.calls().is_empty(),
            "verdict: {verdict_recorded}: the cut step is not recovered"
        );
        assert_eq!(
            fixture.status(),
            ExecutionStatus::Completed,
            "verdict: {verdict_recorded}"
        );
        if verdict_recorded {
            fixture.applied("transition-1", transition.clone()).await;
        } else {
            let reason = fixture.rejected("transition-1", transition.clone()).await;
            assert!(reason.contains("stopped while"), "{reason}");
        }
    }
}

/// A new step choice and an exit command the lost runner already took up
/// are given to one launch, the recorded one last. The new choice is the
/// move of this launch and takes the comment left on the pause. The
/// recorded command is answered from its record (a rejection, as only its
/// start was recorded) and does not stop the launch as a refused move.
#[tokio::test]
async fn a_new_step_choice_takes_the_comment_before_a_recorded_command_repeated_at_the_launch() {
    let root = TempRoot::new();
    let storage = paused_between_steps(&root).await;
    TaskStorage::new(&storage)
        .begin_command("transition-1")
        .unwrap();
    let mut fixture = resumed(&root, &storage, Some(launch_with_comment("pod-2")));
    let choice = select_step("one", Some("Use the new API."));
    let transition = OperatorCommand::Transition {
        target: "completed".to_string(),
        forced: false,
        reason: None,
    };
    fixture.session.startup_commands = vec![
        queued("select-1", choice.clone()),
        queued("transition-1", transition.clone()),
    ];

    assert_eq!(fixture.begin().await, None, "the launch is not refused");
    fixture.settled().await;

    let calls = fixture.agent.calls();
    assert_eq!(calls.len(), 2, "the chosen step, then the one after it");
    let first = &calls[0].prompt;
    assert!(first.contains("First."), "{first}");
    let note = first.find("Use the new API.").expect("the note");
    let comment = first.find("Mind the flaky test.").expect("the comment");
    assert!(note < comment, "the choice takes the comment: {first}");
    assert_eq!(fixture.status(), ExecutionStatus::Completed);
    fixture.applied("select-1", choice).await;
    let reason = fixture.rejected("transition-1", transition).await;
    assert!(reason.contains("stopped while"), "{reason}");
}

/// The owner wrote to the agent of a failed step: the launch recovers the
/// step in the session it failed in, instead of refusing the comment.
#[tokio::test]
async fn a_comment_on_a_failed_step_continues_the_session_it_failed_in() {
    let root = TempRoot::new();
    let storage = failed_in_a_session(&root).await;
    let mut fixture = resumed(&root, &storage, Some(launch_with_comment("pod-2")));

    assert_eq!(fixture.begin().await, None);
    fixture.settled().await;

    assert_eq!(fixture.status(), ExecutionStatus::Completed);
    let calls = fixture.agent.calls();
    assert_eq!(calls[0].resume_session.as_deref(), Some("s-failed"));
    assert_eq!(calls[0].prompt, "Mind the flaky test.");
    assert_eq!(fixture.session.untaken_resume_message().unwrap(), None);
}

/// A failed step stays failed on a launch with no comment to give: none was
/// left, or this storage gave it before a restart.
#[tokio::test]
async fn a_failed_step_without_a_comment_to_give_stays_failed() {
    for given_before in [false, true] {
        let root = TempRoot::new();
        let storage = failed_in_a_session(&root).await;
        let launch = given_before.then(|| launch_with_comment("pod-2"));
        if given_before {
            TaskStorage::new(&storage)
                .record_consumed_input("resume-message:c-1")
                .unwrap();
        }
        let mut fixture = resumed(&root, &storage, launch);

        assert_eq!(fixture.begin().await, None);
        fixture.settled().await;

        assert_eq!(fixture.status(), ExecutionStatus::Failed, "{given_before}");
        assert!(fixture.agent.calls().is_empty(), "{given_before}");
    }
}

/// A comment that reached a launch whose execution cannot take it (it waits
/// for an event or has ended) does not stop the launch: the execution stays
/// as it was, and the comment stays to be given.
#[tokio::test]
async fn a_comment_the_execution_cannot_take_stays_stored_and_the_launch_goes_on() {
    for status in [ExecutionStatus::WaitingForEvent, ExecutionStatus::Completed] {
        let root = TempRoot::new();
        let storage = paused_between_steps(&root).await;
        let store = TaskStorage::new(&storage).store();
        let execution_id = store.list_execution_ids().unwrap().remove(0);
        let mut execution = store.load_execution(&execution_id).unwrap();
        execution.status = status;
        store.save_execution(&execution).unwrap();
        let mut fixture = resumed(&root, &storage, Some(launch_with_comment("pod-2")));

        assert_eq!(fixture.begin().await, None, "{status:?}");
        fixture.settled().await;

        assert_eq!(fixture.status(), status);
        assert!(fixture.agent.calls().is_empty(), "{status:?}");
        assert_eq!(
            fixture.session.taken_resume_message_key(),
            None,
            "{status:?}"
        );
        assert!(
            fixture.session.untaken_resume_message().unwrap().is_some(),
            "{status:?}"
        );
    }
}
// ---------------------------------------------------------------------------
// A `decision` gate on an observer queue (U2)
// ---------------------------------------------------------------------------

/// An agent step that reports a merge request, then a gate on the queue
/// `mr-review` whose params name it.
const WATCHED_GATE: &str = r#"
schema: v2
name: watched-gate
version: 1
states:
  work:
    action:
      type: agent
      message: Open the merge request.
    variables:
      - { name: mr_url, description: The merge request. }
    exit:
      requires_variables: [mr_url]
      next: review
  review:
    action:
      type: decision
      by: human
      message: Review the merge request.
      watch:
        queue: mr-review
        params:
          mr_url: "{{ context.mr_url }}"
          label: w CR
    variables:
      - { name: comment, type: text, description: What to change. }
    choices:
      approve:
        description: Merge it.
        next: completed
      revise:
        requires_variables: [comment]
        next: work
  completed:
    description: Done.
terminal_states:
  completed: completed
"#;

const MR_URL: &str = "https://git.example.com/a/-/merge_requests/17";

/// The gate [`WATCHED_GATE`] reports: its step and its params rendered.
fn expected_gate_watch() -> ReportedGate {
    ReportedGate {
        step: "review".to_string(),
        params: [("label", "w CR"), ("mr_url", MR_URL)]
            .into_iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect(),
    }
}

/// A runner whose execution waits at the watched gate.
async fn waiting_at_the_watched_gate(root: &TempRoot, storage: &Path, pod: &str) -> Fixture {
    let path = harness_path(root, &["claude"]);
    let mut fixture = Fixture::new(
        root,
        storage,
        pod,
        &spec(WATCHED_GATE, "claude-code"),
        Agent::new(
            vec![Reply::Variables("exit", json!({ "mr_url": MR_URL }))],
            Reply::Label("exit"),
        ),
        Conductor::silent(),
        &path,
    );
    fixture.begin().await;
    fixture.settled().await;
    assert_eq!(fixture.status(), ExecutionStatus::InputNeeded);
    fixture
}

/// Key Flow 1: the snapshot carries the gate's step and its params rendered
/// when the gate started, beside the pending input whose id is the episode.
/// The wire form holds only those: the queue, the choices and the variables
/// are the server's to take from the pinned workflow.
#[tokio::test]
async fn a_watched_gate_reports_its_rendered_watch_beside_the_pending_input() {
    let root = TempRoot::new();
    let mut fixture = waiting_at_the_watched_gate(&root, &root.dir("storage"), "pod-1").await;

    let snapshot = fixture.snapshot();

    assert_eq!(snapshot.gate_watch, Some(expected_gate_watch()));
    let pending = snapshot.pending_input.as_ref().expect("the gate waits");
    assert_eq!(
        Some(pending.id.clone()),
        fixture.session.pending_input_id().unwrap()
    );
    let request = snapshot.to_request().expect("encode the snapshot");
    assert_eq!(request.gate_watch, Some(expected_gate_watch()));
    let wire = serde_json::to_value(&request).unwrap();
    assert_eq!(
        wire["gate_watch"],
        json!({ "step": "review", "params": { "label": "w CR", "mr_url": MR_URL } })
    );
    let decoded: narsor_protocol::controller::RunnerSnapshotRequest =
        serde_json::from_value(wire).unwrap();
    assert_eq!(
        RunnerSnapshot::from_request(decoded).expect("decode the snapshot"),
        snapshot
    );
}

/// R4: a manual answer still works on a watched gate, and the snapshot after
/// it has no gate watch.
#[tokio::test]
async fn an_answered_watched_gate_reports_no_watch() {
    let root = TempRoot::new();
    let mut fixture = waiting_at_the_watched_gate(&root, &root.dir("storage"), "pod-1").await;
    let pending = fixture.session.pending_input_id().unwrap().expect("a gate");

    let verdict = fixture
        .session
        .take_input(DeliveredInput {
            input_id: "answer-1".to_string(),
            pending_input_id: pending,
            delivery: narsor_protocol::api::HumanInputDeliveryDto {
                chosen_label: Some("approve".to_string()),
                ..Default::default()
            },
            observer: None,
        })
        .expect("take the answer");
    assert_eq!(verdict, InputVerdict::Taken { first: true });
    fixture.settled().await;

    assert_eq!(fixture.status(), ExecutionStatus::Completed);
    let snapshot = fixture.snapshot();
    assert_eq!(snapshot.gate_watch, None);
    assert_eq!(snapshot.pending_input, None);
}

/// R15, R22: an answer the control plane hands over for an observer's
/// script is recorded as the observer's, with its run and its reason.
#[tokio::test]
async fn an_observers_answer_is_recorded_with_its_run_and_reason() {
    let root = TempRoot::new();
    let mut fixture = waiting_at_the_watched_gate(&root, &root.dir("storage"), "pod-1").await;
    let pending = fixture.session.pending_input_id().unwrap().expect("a gate");
    let observer = narsor_protocol::controller::TaskProvenance {
        observer_id: "obs-1".to_string(),
        observer_name: "gitlab-mr".to_string(),
        run_id: "obs-1.3".to_string(),
    };

    let verdict = fixture
        .session
        .take_input(DeliveredInput {
            input_id: "answer-1".to_string(),
            pending_input_id: pending.clone(),
            delivery: narsor_protocol::api::HumanInputDeliveryDto {
                chosen_label: Some("approve".to_string()),
                comment: Some("label removed".to_string()),
                episode: Some(pending),
                ..Default::default()
            },
            observer: Some(observer.clone()),
        })
        .expect("take the answer");
    assert_eq!(verdict, InputVerdict::Taken { first: true });
    fixture.settled().await;

    let answer = fixture
        .events()
        .into_iter()
        .find_map(|event| match event {
            EventData::HumanInputReceived {
                answered_by,
                output_label,
                comment,
                observer,
                ..
            } => Some((answered_by, output_label, comment, observer)),
            _ => None,
        })
        .expect("the answer is in the log");
    assert_eq!(
        answer,
        (
            Some(AnsweredBy::Observer),
            Some("approve".to_string()),
            Some("label removed".to_string()),
            Some(observer)
        )
    );
    assert_eq!(fixture.status(), ExecutionStatus::Completed);
}

/// R17: a runner relaunched while its task waits at the gate reports the
/// same episode and the same watch; nothing is rendered again.
#[tokio::test]
async fn a_relaunched_runner_reports_the_same_watch_for_the_same_episode() {
    let root = TempRoot::new();
    let storage = root.dir("storage");
    let mut first = waiting_at_the_watched_gate(&root, &storage, "pod-1").await;
    let before = first.snapshot();
    drop(first);
    let path = harness_path(&root, &["claude"]);
    let mut fixture = Fixture::new(
        &root,
        &storage,
        "pod-2",
        &spec(WATCHED_GATE, "claude-code"),
        Agent::new(vec![], Reply::Label("exit")),
        Conductor::silent(),
        &path,
    );
    fixture.session.link.launch = Some(RunnerLaunchView {
        incarnation: "pod-2".to_string(),
        launch_generation: 2,
        authorized_by: Some(OwnerCommand::Resume),
        authorized_by_actor: Some(CommandActor::Policy),
        resume_message: None,
    });

    assert_eq!(fixture.begin().await, None);
    fixture.settled().await;

    assert_eq!(fixture.status(), ExecutionStatus::InputNeeded);
    let after = fixture.snapshot();
    assert_eq!(
        after.pending_input.map(|pending| pending.id),
        before.pending_input.map(|pending| pending.id)
    );
    assert_eq!(after.gate_watch, Some(expected_gate_watch()));
    assert!(fixture.agent.calls().is_empty(), "the work is not redone");
}

// ---------------------------------------------------------------------------
// A snapshot the control plane refuses as too large
// ---------------------------------------------------------------------------

/// A control plane that answers every request with the `413` of a snapshot
/// over the size limit, and keeps the request lines it got.
async fn plane_refusing_every_snapshot() -> (String, Arc<Mutex<Vec<String>>>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen = Arc::clone(&requests);
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let mut buffer = vec![0u8; 65536];
            let n = socket.read(&mut buffer).await.unwrap_or(0);
            let text = String::from_utf8_lossy(&buffer[..n]);
            seen.lock()
                .unwrap()
                .push(text.lines().next().unwrap_or_default().to_string());
            let _ = socket
                .write_all(
                    b"HTTP/1.1 413 Payload Too Large\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                )
                .await;
        }
    });
    (url, requests)
}

/// What the runner logs while the guard lives. The runtime of a test has
/// one thread, so a subscriber set for the thread sees every event.
fn capture_logs() -> (Arc<Mutex<Vec<u8>>>, tracing::subscriber::DefaultGuard) {
    struct LogWriter(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for LogWriter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let logs = Arc::new(Mutex::new(Vec::new()));
    let writer = Arc::clone(&logs);
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || LogWriter(Arc::clone(&writer)))
        .with_ansi(false)
        .finish();
    (logs, tracing::subscriber::set_default(subscriber))
}

/// The runner adds no size check: it sends the snapshot, and when the control
/// plane refuses it as too large, it logs the reason, waits as after any
/// failed request, and does not ask for a new credential. A pause that waits
/// for its safe point to be taken goes on sending it.
#[tokio::test]
async fn a_snapshot_refused_as_too_large_is_logged_and_sent_again_later_without_a_renewal() {
    let (logs, _guard) = capture_logs();
    for sender in ["report", "finish_at_safe_point"] {
        let root = TempRoot::new();
        let mut fixture = Fixture::start(
            &root,
            &spec(ONE_STEP, "claude-code"),
            Agent::new(vec![], Reply::Hang),
        );
        let (url, requests) = plane_refusing_every_snapshot().await;
        fixture.session.link.base_url = url;
        fs::write(&fixture.session.link.credential_file, "token").unwrap();
        logs.lock().unwrap().clear();

        if sender == "report" {
            assert!(!fixture.session.report().await.expect("report"), "{sender}");
        } else {
            let finished = tokio::time::timeout(
                Duration::from_millis(300),
                fixture.session.finish_at_safe_point(),
            )
            .await;
            assert!(finished.is_err(), "{sender}: the safe point is never taken");
        }

        let link = &fixture.session.link;
        assert!(link.failures >= 1, "{sender}: the failure backs off");
        assert!(!link.renewal_wanted, "{sender}: no renewal is asked for");
        assert!(link.client.is_some(), "{sender}: the credential stays");
        let requests = requests.lock().unwrap().clone();
        assert!(!requests.is_empty(), "{sender}: the snapshot was sent");
        assert!(
            requests
                .iter()
                .all(|line| line.starts_with("POST /runner/v1/snapshots")),
            "{sender}: {requests:?}"
        );
        let log = String::from_utf8(logs.lock().unwrap().clone()).unwrap();
        let refusals = log
            .lines()
            .filter(|line| line.contains("WARN") && line.contains("snapshot_too_large"))
            .count();
        assert!(refusals >= 1, "{sender}: {log}");
        if sender == "report" {
            assert_eq!((requests.len(), refusals, link.failures), (1, 1, 1));
        }
    }
}

// ---------------------------------------------------------------------------
// The runner-state file (R7, R11, R17)
// ---------------------------------------------------------------------------

/// What the runner-state file of the fixture's execution says now.
fn state_file(fixture: &Fixture) -> Value {
    let path = fixture
        .session
        .engine
        .store()
        .paths()
        .runner_state_file(&fixture.execution_id());
    serde_json::from_slice(&fs::read(path).expect("the runner-state file")).expect("valid JSON")
}

fn session_started(model: &str, effort: &str) -> EventData {
    EventData::AgentSessionStarted {
        session_id: "s-1".to_string(),
        harness: "claude-code".to_string(),
        action_execution_id: Some("act-1".to_string()),
        resumed_session: None,
        model: Some(model.to_string()),
        effort: Some(effort.to_string()),
    }
}

/// The file follows an attempt: active with its model while it runs, and
/// without both once it ends. A pause shows as requested until the pass
/// stops at its boundary. The snapshot's own fields stay as they were.
#[tokio::test]
async fn the_runner_state_file_follows_the_attempt_and_the_pause_request() {
    let root = TempRoot::new();
    let gate = Arc::new(Notify::new());
    let agent = Agent::new(vec![Reply::After(Arc::clone(&gate), "done")], Reply::Hang);
    let mut fixture = Fixture::start(&root, &spec(TWO_STEPS, "claude-code"), agent);
    fixture.begin().await;
    fixture.agent_called(1).await;

    fixture
        .session
        .follow_attempt(&session_started("large", "high"));
    fixture.session.engine.pause(&fixture.execution_id());
    fixture.session.sync_runner_state(None);
    let running = state_file(&fixture);
    assert_eq!(running["pass_active"], true);
    assert_eq!(running["pause_requested"], true);
    assert_eq!(
        running["attempt"],
        json!({ "model": "large", "effort": "high" })
    );
    assert_eq!(running["version"], 1);

    gate.notify_one();
    fixture.settled().await;
    fixture
        .session
        .follow_attempt(&EventData::AgentSessionCompleted {
            session_id: "s-1".to_string(),
            action_execution_id: Some("act-1".to_string()),
            harness_session_id: None,
        });
    fixture.session.sync_runner_state(None);
    let stopped = state_file(&fixture);
    assert_eq!(stopped["pass_active"], false);
    assert_eq!(stopped["pause_requested"], false);
    assert!(stopped.get("attempt").is_none(), "{stopped}");
    assert!(
        !fixture.snapshot().safe_point,
        "only a stopping runner claims one"
    );
}

/// The file is written only when it changed, and a reader that sees a
/// field it does not know still reads the rest.
#[tokio::test]
async fn an_unchanged_runner_state_is_not_written_again() {
    let root = TempRoot::new();
    let agent = Agent::new(vec![], Reply::Label("done"));
    let mut fixture = Fixture::start(&root, &spec(ONE_STEP, "claude-code"), agent);
    fixture.begin().await;
    fixture.settled().await;
    fixture.session.sync_runner_state(None);
    let path = fixture
        .session
        .engine
        .store()
        .paths()
        .runner_state_file(&fixture.execution_id());
    fs::write(&path, "marker").unwrap();

    fixture.session.sync_runner_state(None);
    assert_eq!(fs::read_to_string(&path).unwrap(), "marker", "no new write");

    let mut value = serde_json::to_value(fixture.session.runner_state(None)).unwrap();
    value["added_later"] = json!(true);
    let read: runner_state::RunnerState = serde_json::from_value(value).unwrap();
    assert_eq!(read, fixture.session.runner_state(None));
}

/// A step parked on the usage limit shows the wait and its end time, in
/// the file and in the snapshot alike.
#[tokio::test]
async fn the_runner_state_shows_a_usage_limit_wait_with_its_end() {
    let root = TempRoot::new();
    let storage = paused_between_steps(&root).await;
    let mut fixture = resumed(&root, &storage, None);
    let store = fixture.session.engine.store().clone();
    let execution_id = store.list_execution_ids().unwrap().remove(0);
    fixture.session.execution_id = Some(execution_id.clone());
    let resets_at = Utc::now() + chrono::Duration::hours(4);
    let mut execution = store.load_execution(&execution_id).unwrap();
    execution.metadata["engine"] = json!({ "usage_wait": {
        "state_id": "two",
        "action_execution_id": "act-2",
        "attempt": 1,
        "harness": "claude-code",
        "harness_session_id": "h-1",
        "resets_at": resets_at,
    }});
    store.save_execution(&execution).unwrap();

    let snapshot = fixture.snapshot();
    let state = state_file(&fixture);
    assert_eq!(state["usage_wait"]["harness"], "claude-code");
    assert_eq!(
        state["usage_wait"]["resets_at"],
        serde_json::to_value(resets_at).unwrap()
    );
    let wait = snapshot.usage_wait.expect("the snapshot says it too");
    assert_eq!(
        (wait.harness.as_str(), wait.resets_at),
        ("claude-code", Some(resets_at))
    );
}

/// A runner that starts on storage with a file left by an earlier one says
/// "starting" first, and carries nothing stale of the earlier attempt once
/// it has started.
#[tokio::test]
async fn a_started_runner_leaves_no_stale_attempt_in_the_state_file() {
    let root = TempRoot::new();
    let storage = paused_between_steps(&root).await;
    let mut fixture = resumed(&root, &storage, None);
    assert!(fixture.session.runner_state(None).starting);
    let execution_id = fixture
        .session
        .engine
        .store()
        .list_execution_ids()
        .unwrap()
        .remove(0);
    let path = fixture
        .session
        .engine
        .store()
        .paths()
        .runner_state_file(&execution_id);
    fs::write(
        &path,
        json!({ "version": 1, "pass_active": true, "directive": "continue",
                "attempt": { "model": "large", "effort": "high" } })
        .to_string(),
    )
    .unwrap();

    fixture.begin().await;
    fixture.settled().await;
    fixture.session.sync_runner_state(None);

    let state = state_file(&fixture);
    assert_eq!(state["starting"], false);
    assert_eq!(state["pass_active"], false);
    assert!(state.get("attempt").is_none(), "{state}");
}

// ---------------------------------------------------------------------------
// Operations of the conductor (U4, R14, R17-R19)
// ---------------------------------------------------------------------------

/// Two agent steps and a global variable the conductor may set.
const PLAN_AND_IMPLEMENT: &str = r#"
schema: v2
name: plan-and-implement
version: 1
states:
  plan:
    action:
      type: agent
      message: Plan.
    variables:
      - name: mode
        type: select
        options: [fast, careful]
    choices:
      done:
        next: implement
  implement:
    action:
      type: agent
      message: Implement.
    choices:
      done:
        next: completed
  completed:
    description: Done.
terminal_states:
  completed: completed
"#;

fn operation(
    token: &str,
    name: &str,
    arguments: Value,
) -> narsor_protocol::conductor_ops::OperationRequest {
    narsor_protocol::conductor_ops::OperationRequest {
        token: token.to_string(),
        operation: name.to_string(),
        arguments,
    }
}

/// The operation entries of `thread`, with their payloads.
fn operation_entries(fixture: &Fixture, thread: &str) -> Vec<crate::conductor::ChatEntry> {
    fixture
        .conductor_view_of(Some(thread))
        .chat
        .into_iter()
        .filter(|entry| entry.kind == crate::conductor::ChatEntryKind::Operation)
        .collect()
}

/// Covers AE4: `task_status` answers from the live state, not from what the
/// turn started with. A refused call (no turn) leaves the task alone.
#[tokio::test]
async fn task_status_follows_the_task_from_plan_to_implement() {
    let root = TempRoot::new();
    let gate = Arc::new(Notify::new());
    let agent = Agent::new(vec![Reply::After(Arc::clone(&gate), "done")], Reply::Hang);
    let mut fixture = Fixture::start(&root, &spec(PLAN_AND_IMPLEMENT, "claude-code"), agent);
    fixture.begin().await;
    fixture.agent_called(1).await;
    let turn = fixture.session.operations.tokens.issue_turn_token("main");

    let before =
        fixture
            .session
            .run_operation(&operation(turn.token(), "task_status", Value::Null));
    gate.notify_one();
    fixture.agent_called(2).await;
    let after = fixture
        .session
        .run_operation(&operation(turn.token(), "task_status", Value::Null));
    let ended = turn.token().to_string();
    turn.revoke();
    let late = fixture
        .session
        .run_operation(&operation(&ended, "task_status", Value::Null));

    let before = before.data.expect("a status");
    let after = after.data.expect("a status");
    assert_eq!(before["workflow_state"], "plan");
    assert_eq!(after["workflow_state"], "implement");
    assert_eq!(after["runner"]["pass_active"], true);
    assert_eq!(
        late.status,
        narsor_protocol::conductor_ops::OperationStatus::Refused
    );
}

/// A variable set during a turn: the reply, one `Operation` entry in the
/// thread of the turn (and none in the main thread), one event; a call
/// that names a transition changes nothing (AE5) and a late token neither.
#[tokio::test]
async fn a_queued_edit_and_a_transition_call_are_recorded_in_the_thread_of_the_turn() {
    let root = TempRoot::new();
    let agent = Agent::new(vec![], Reply::Hang);
    let mut fixture = Fixture::start(&root, &spec(PLAN_AND_IMPLEMENT, "claude-code"), agent);
    fixture.begin().await;
    fixture.agent_called(1).await;
    let thread = fixture
        .session
        .conductor
        .registry()
        .unwrap()
        .actor(&fixture.execution_id())
        .unwrap()
        .create_thread()
        .unwrap();
    let turn = fixture
        .session
        .operations
        .tokens
        .issue_turn_token(&thread.id);
    let state_before = fixture.execution().current_state;

    let set = fixture.session.run_operation(&operation(
        turn.token(),
        "set_variables",
        json!({ "values": { "mode": "careful" } }),
    ));
    let transition = fixture.session.run_operation(&operation(
        turn.token(),
        "transition",
        json!({ "to": "completed" }),
    ));
    let ended = turn.token().to_string();
    turn.revoke();
    let late = fixture.session.run_operation(&operation(
        &ended,
        "set_variables",
        json!({ "values": { "mode": "fast" } }),
    ));

    use narsor_protocol::conductor_ops::OperationStatus::{Queued, Refused};
    assert_eq!(
        set.status, Queued,
        "the step runs, so the edit waits for its end"
    );
    assert_eq!((transition.status, late.status), (Refused, Refused));
    assert_eq!(fixture.execution().current_state, state_before);
    let entries = operation_entries(&fixture, &thread.id);
    assert_eq!(
        entries.len(),
        2,
        "the edit and the refused transition: {entries:?}"
    );
    assert!(
        entries[0].text.starts_with("set_variables: queued"),
        "{}",
        entries[0].text
    );
    assert!(
        entries[1].text.starts_with("transition: refused"),
        "{}",
        entries[1].text
    );
    assert!(operation_entries(&fixture, crate::conductor::MAIN_THREAD_ID).is_empty());
    let changed: Vec<_> = fixture
        .events()
        .into_iter()
        .filter(|event| matches!(event, EventData::VariableChangedByConductor { .. }))
        .collect();
    assert!(
        changed.is_empty(),
        "queued: the pass writes the event at its boundary"
    );
    assert!(fixture
        .session
        .engine
        .store()
        .paths()
        .pending_edits_file(&fixture.execution_id())
        .exists());
}

/// With no pass running the edit is applied at once, and each of two calls
/// of the turn gets its own record, in order.
#[tokio::test]
async fn set_variables_without_a_pass_is_applied_with_one_event_and_one_record_each() {
    let root = TempRoot::new();
    let gate = Arc::new(Notify::new());
    let agent = Agent::new(vec![Reply::After(Arc::clone(&gate), "done")], Reply::Hang);
    let mut fixture = Fixture::start(&root, &spec(PLAN_AND_IMPLEMENT, "claude-code"), agent);
    fixture.begin().await;
    fixture.agent_called(1).await;
    fixture.session.engine.pause(&fixture.execution_id());
    gate.notify_one();
    fixture.settled().await;
    assert_eq!(fixture.status(), ExecutionStatus::Paused);
    let turn = fixture.session.operations.tokens.issue_turn_token("main");

    let first = fixture.session.run_operation(&operation(
        turn.token(),
        "set_variables",
        json!({ "values": { "mode": "careful" } }),
    ));
    let second = fixture.session.run_operation(&operation(
        turn.token(),
        "set_variables",
        json!({ "values": { "mode": "fast" } }),
    ));

    use narsor_protocol::conductor_ops::OperationStatus::Applied;
    assert_eq!((first.status, second.status), (Applied, Applied));
    let entries = operation_entries(&fixture, "main");
    assert_eq!(entries.len(), 2);
    assert_eq!(
        entries[0].payload.as_ref().unwrap()["changes"][0]["to"],
        "careful"
    );
    assert_eq!(
        entries[1].payload.as_ref().unwrap()["changes"][0]["from"],
        "careful"
    );
    let events: Vec<_> = fixture
        .events()
        .into_iter()
        .filter_map(|event| match event {
            EventData::VariableChangedByConductor { to, .. } => Some(to),
            _ => None,
        })
        .collect();
    assert_eq!(events, vec![json!("careful"), json!("fast")]);
}

/// Asks the session for one operation the way the socket does, and waits
/// for the reply.
async fn ask_operation(
    fixture: &Fixture,
    token: &str,
    name: &str,
    arguments: Value,
) -> narsor_protocol::conductor_ops::OperationReply {
    let (reply, answer) = tokio::sync::oneshot::channel();
    fixture.session.handle_operation(operations::OperationCall {
        request: operation(token, name, arguments),
        reply,
    });
    answer.await.expect("the operation replies")
}

/// U6: a clone, a push of a new branch and a push to the task's branch run
/// in tasks of their own, reply when done, and leave one record each.
#[tokio::test]
async fn repository_operations_reply_when_done_and_leave_one_record_each() {
    use narsor_protocol::conductor_ops::OperationStatus::{Applied, Refused};
    let root = TempRoot::new();
    let spec = two_repository_spec(&root, WORKSPACES);
    let mut fixture = Fixture::start(&root, &spec, Agent::new(vec![], Reply::Hang));
    fixture.begin().await;
    fixture.readings_settled().await;
    fixture.session.operations.set_repository_ops(
        crate::workspace::conductor_repos::RepositoryOps::new(
            GitAccess::PinnedOnly {
                home: root.dir("git-home"),
            },
            crate::workspace::conductor_repos::RepositoryTokens::none(),
        )
        .with_local_remotes_for_tests(),
    );
    let turn = fixture.session.operations.tokens.issue_turn_token("main");
    let origin = root.0.join("code-origin");

    let cloned = ask_operation(
        &fixture,
        turn.token(),
        "repo_clone",
        json!({ "repository": "code" }),
    )
    .await;
    let clone = fixture.session.storage.conductor_own_dir().join("code");
    fs::write(clone.join("follow-up.md"), "notes\n").unwrap();
    git(&clone, &["add", "."]);
    git(&clone, &["commit", "-q", "-m", "follow-up"]);
    let pushed = ask_operation(
        &fixture,
        turn.token(),
        "repo_push_branch",
        json!({ "repository": "code", "branch": "docs/follow-up" }),
    )
    .await;
    let to_task_branch = ask_operation(
        &fixture,
        turn.token(),
        "repo_push_branch",
        json!({ "repository": "code", "branch": "main" }),
    )
    .await;
    let stranger = ask_operation(
        &fixture,
        turn.token(),
        "repo_push_branch",
        json!({ "repository": "elsewhere", "branch": "x" }),
    )
    .await;

    assert_eq!(cloned.status, Applied, "{}", cloned.message);
    assert_eq!(pushed.status, Applied, "{}", pushed.message);
    assert_eq!(to_task_branch.status, Refused);
    assert_eq!(stranger.status, Refused);
    assert_eq!(
        git(&origin, &["rev-parse", "refs/heads/docs/follow-up"]),
        git(&clone, &["rev-parse", "HEAD"])
    );
    let records: Vec<String> = operation_entries(&fixture, "main")
        .into_iter()
        .map(|entry| entry.text)
        .collect();
    assert_eq!(records.len(), 4, "{records:?}");
    assert!(
        records[0].starts_with("repo_clone: applied"),
        "{}",
        records[0]
    );
    assert!(
        records[1].starts_with("repo_push_branch: applied"),
        "{}",
        records[1]
    );
    assert!(
        records[2].starts_with("repo_push_branch: refused"),
        "{}",
        records[2]
    );
}

/// A chat file from a newer version that holds an entry kind this one does
/// not know still loads.
#[test]
fn a_chat_entry_of_an_unknown_kind_still_loads() {
    let entry: crate::conductor::ChatEntry = serde_json::from_value(json!({
        "id": "e-1", "sequence": 1, "at": "2026-12-04T10:00:00Z",
        "author": "conductor", "kind": "from_the_future", "text": "hi"
    }))
    .unwrap();
    assert_eq!(entry.kind, crate::conductor::ChatEntryKind::Unknown);
}
