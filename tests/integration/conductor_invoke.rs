//! Integration tests for the invocation of the conductor (U9, KTD5, KTD6).
//!
//! The conductor runs on the fake harness of `tests/fixtures/harness`, so
//! what is under test is everything narsor does around a real process: the
//! harness chosen at each invocation, the read-only arguments and the
//! working directory, the snapshot and the prompt, the checking of the
//! answer, and the one repeat of R24 the actor adds on top.

use crate::engine_support;

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use engine_support::{fixtures, workflow, Harness};
use narsor_engine::conductor::snapshot::{render, AttemptConversation, SnapshotInput};
use narsor_engine::conductor::{
    prompt::{conductor_prompt, conductor_prompt_for},
    Autopilot, ChatAuthor, ChatEntry, ChatEntryKind, ConductorAccess, ConductorActor,
    ConductorRegistry, ConductorResponse, ConductorStore, Decision, DecisionKind, HarnessInvoker,
    Invocation, InvocationOutcome, LiveHarness, QueuedRequest, ResponseError, MAIN_THREAD_ID,
};
use narsor_engine::domain::{
    ArtifactReference, ChoiceDefinition, ConductorOutcome, ConductorPurpose, ConductorTrigger,
    Confidence, Event, EventData,
};
use narsor_engine::engine::actions::harness::{
    ClaudeCodeAdapter, CodexAdapter, HarnessRegistry, OpenCodeAdapter,
};
use narsor_engine::engine::{DefaultHarnessSource, Engine, ReadingSink, UsageReading};
use narsor_engine::persistence::{ConversationSource, DefaultHarnessSelector};
use serde_json::{json, Value};

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

/// The fake harness CLI, installed in a directory of its own (see
/// `tests/actions_agent.rs` for why it is renamed into place).
struct FakeHarness {
    dir: PathBuf,
    program: PathBuf,
}

impl FakeHarness {
    fn install(dir: PathBuf) -> Self {
        fs::create_dir_all(&dir).expect("create the harness directory");
        let source = fixtures().join("harness/fake_harness.sh");
        let program = dir.join("fake_harness.sh");
        let temp = dir.join(format!(".fake_harness.sh.{}.tmp", uuid::Uuid::new_v4()));
        fs::copy(&source, &temp).expect("copy the fake harness");
        fs::rename(&temp, &program).expect("move the fake harness into place");
        Self { dir, program }
    }

    fn program(&self) -> String {
        self.program.to_string_lossy().into_owned()
    }

    fn answers(&self, stdout: &str) -> &Self {
        fs::write(self.dir.join("stdout"), stdout).expect("write the answer");
        self
    }

    fn answers_on_call(&self, nth: usize, stdout: &str) -> &Self {
        fs::write(self.dir.join(format!("stdout.{nth}")), stdout).expect("write the answer");
        self
    }

    fn fails(&self, code: i32, stderr: &str) -> &Self {
        fs::write(self.dir.join("exit"), code.to_string()).expect("write the exit code");
        fs::write(self.dir.join("stderr"), stderr).expect("write the stderr");
        self
    }

    fn fails_on_call(&self, nth: usize, code: i32, stderr: &str) -> &Self {
        fs::write(self.dir.join(format!("exit.{nth}")), code.to_string())
            .expect("write the exit code");
        fs::write(self.dir.join(format!("stderr.{nth}")), stderr).expect("write the stderr");
        self
    }

    fn sleeps(&self, seconds: u64) -> &Self {
        fs::write(self.dir.join("sleep"), seconds.to_string()).expect("write the sleep");
        self
    }

    fn args(&self, nth: usize) -> Vec<String> {
        let raw = fs::read_to_string(self.dir.join(format!("args.{nth}")))
            .expect("the harness recorded its arguments");
        raw.split("\n--%ARG%--\n")
            .filter(|arg| !arg.is_empty())
            .map(str::to_string)
            .collect()
    }

    fn mcp_config(&self, nth: usize) -> String {
        fs::read_to_string(self.dir.join(format!("mcp_config.{nth}")))
            .expect("the harness recorded its MCP config")
    }

    fn mcp_config_modes(&self, nth: usize) -> String {
        fs::read_to_string(self.dir.join(format!("mcp_config_mode.{nth}")))
            .expect("the harness recorded the modes")
            .trim()
            .to_string()
    }

    fn stdin(&self, nth: usize) -> String {
        fs::read_to_string(self.dir.join(format!("stdin.{nth}")))
            .expect("the harness recorded its stdin")
    }

    fn cwd(&self, nth: usize) -> PathBuf {
        PathBuf::from(read_line(&self.dir.join(format!("cwd.{nth}"))))
    }

    fn action_id(&self, nth: usize) -> String {
        read_line(&self.dir.join(format!("action_id.{nth}")))
    }

    fn calls(&self) -> usize {
        fs::read_to_string(self.dir.join("count"))
            .map(|raw| raw.trim().parse().expect("the count is a number"))
            .unwrap_or(0)
    }
}

fn read_line(path: &Path) -> String {
    fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
        .trim_end()
        .to_string()
}

/// A Claude Code `result` line carrying `text`.
fn claude_answer(text: &str) -> String {
    format!(
        "{}\n",
        json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "session_id": "conductor-session",
            "result": text,
        })
    )
}

/// An opencode stream whose final text is `text`.
fn opencode_answer(text: &str) -> String {
    format!(
        "{}\n{}\n",
        json!({ "type": "text", "sessionID": "conductor-session", "text": text }),
        json!({ "type": "step_finish", "sessionID": "conductor-session" }),
    )
}

/// A codex stream whose final message is `text`.
fn codex_answer(text: &str) -> String {
    format!(
        "{}\n{}\n{}\n",
        json!({ "type": "thread.started", "thread_id": "conductor-thread" }),
        json!({ "type": "item.completed", "item": { "type": "agent_message", "text": text } }),
        json!({ "type": "turn.completed" }),
    )
}

const CHOOSE_DONE: &str = r#"The agent ran the step to the end; its last message says the work is done.
{"decision": "choose_output", "label": "done", "artifacts": {"report": "docs/report.md"}, "variables": {"ok": true},
 "confidence": "high", "rationale": "The conversation ends with the work finished."}"#;

/// A started execution of `two_steps`, with its definition pinned, and the
/// fakes of all three harnesses.
struct Fixture {
    harness: Harness,
    engine: Arc<Engine>,
    execution_id: String,
    claude: FakeHarness,
    opencode: FakeHarness,
    codex: FakeHarness,
}

impl Fixture {
    fn new() -> Self {
        let harness = Harness::new();
        let workspace = harness.workspace();
        Self::with_workspace(harness, workspace)
    }

    /// A task of two repositories, `code` (primary) and `docs`, under
    /// `workspace/`.
    fn new_multi_repository() -> Self {
        let harness = Harness::new();
        let root = harness.workspace_dir();
        let repository = |name: &str, primary: bool| {
            let path = root.join(name);
            fs::create_dir_all(&path).expect("create the repository");
            narsor_engine::domain::WorkspaceRepository {
                name: name.to_string(),
                path: path.to_string_lossy().into_owned(),
                primary,
                branch: None,
                repository: None,
                base_commit: None,
            }
        };
        let repositories = vec![repository("code", true), repository("docs", false)];
        let mut workspace =
            narsor_engine::domain::Workspace::local_folder(repositories[0].path.clone());
        workspace.root = Some(root.to_string_lossy().into_owned());
        workspace.repositories = repositories;
        Self::with_workspace(harness, workspace)
    }

    fn with_workspace(harness: Harness, workspace: narsor_engine::domain::Workspace) -> Self {
        let engine = Arc::new(harness.engine());
        let execution = engine
            .start(&workflow("two_steps"), json!({}), workspace)
            .expect("start an execution");
        let yaml = fs::read_to_string(fixtures().join("engine/two_steps.yaml"))
            .expect("read the definition");
        fs::write(harness.store().paths().definition_file(&execution.id), yaml)
            .expect("pin the definition");

        let claude = FakeHarness::install(harness.root().join("claude"));
        let opencode = FakeHarness::install(harness.root().join("opencode"));
        let codex = FakeHarness::install(harness.root().join("codex"));
        Self {
            harness,
            engine,
            execution_id: execution.id,
            claude,
            opencode,
            codex,
        }
    }

    fn registry(&self) -> HarnessRegistry {
        HarnessRegistry::defaults()
            .with_adapter(Arc::new(ClaudeCodeAdapter::with_program(
                self.claude.program(),
            )))
            .with_adapter(Arc::new(OpenCodeAdapter::with_program(
                self.opencode.program(),
            )))
            .with_adapter(Arc::new(CodexAdapter::with_program(self.codex.program())))
    }

    fn work_dir(&self) -> PathBuf {
        self.harness.root().join("work")
    }

    /// An invoker on `harness` over the fakes.
    fn invoker(&self, harness: &str) -> HarnessInvoker {
        HarnessInvoker::new(
            self.harness.store(),
            self.harness.root().join("catalog"),
            self.work_dir(),
        )
        .with_harnesses(self.registry())
        .with_default_harness_source(Arc::new(harness.to_string()))
    }

    fn invocation(&self, trigger: ConductorTrigger, purpose: ConductorPurpose) -> Invocation {
        Invocation {
            invocation_id: "invocation-1".to_string(),
            execution_id: self.execution_id.clone(),
            request: QueuedRequest::new(trigger, purpose).with_episode("episode-1"),
            chat_message: None,
            thread_session: None,
            attempt: 1,
            notes: Default::default(),
        }
    }

    fn rescue(&self) -> Invocation {
        self.invocation(
            ConductorTrigger::OutputRescue,
            ConductorPurpose::ChooseOutput,
        )
    }

    fn events(&self) -> Vec<EventData> {
        self.harness
            .events(&self.execution_id)
            .into_iter()
            .map(|event| event.data)
            .collect()
    }

    fn conductor_store(&self) -> ConductorStore {
        ConductorStore::new(self.harness.store().paths(), &self.execution_id)
    }
}

fn answered(outcome: InvocationOutcome, purpose: ConductorPurpose) -> ConductorResponse {
    match outcome {
        InvocationOutcome::Answered(answer) => {
            ConductorResponse::from_value(answer.response, purpose).expect("a checked response")
        }
        other => panic!("expected an answer, got {other:?}"),
    }
}

fn failed(outcome: InvocationOutcome) -> String {
    match outcome {
        InvocationOutcome::Failed { error, .. } => error,
        other => panic!("expected a failure, got {other:?}"),
    }
}

fn finished_outcomes(events: &[EventData]) -> Vec<ConductorOutcome> {
    events
        .iter()
        .filter_map(|event| match event {
            EventData::ConductorFinished { outcome, .. } => Some(*outcome),
            _ => None,
        })
        .collect()
}

fn started_count(events: &[EventData]) -> usize {
    events
        .iter()
        .filter(|event| matches!(event, EventData::ConductorStarted { .. }))
        .count()
}

// ---------------------------------------------------------------------------
// One invocation
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_valid_answer_parses_to_a_decision_with_high_confidence_and_a_rationale() {
    let fixture = Fixture::new();
    fixture.claude.answers(&claude_answer(CHOOSE_DONE));

    let outcome = fixture
        .invoker("claude-code")
        .invoke_once(&fixture.rescue())
        .await;
    let response = answered(outcome, ConductorPurpose::ChooseOutput);

    assert_eq!(
        response.decision,
        Decision::ChooseOutput {
            label: "done".to_string(),
            artifacts: [("report".to_string(), "docs/report.md".to_string())].into(),
            variables: json!({"ok": true}).as_object().cloned().unwrap(),
        }
    );
    assert_eq!(response.confidence, Confidence::High);
    assert_eq!(
        response.rationale.as_deref(),
        Some("The conversation ends with the work finished.")
    );
}

#[tokio::test]
async fn claude_runs_read_only_in_the_workspace_without_an_action_attempt() {
    let fixture = Fixture::new();
    fixture.claude.answers(&claude_answer(CHOOSE_DONE));
    let before = fixture.events().len();

    fixture
        .invoker("claude-code")
        .invoke_once(&fixture.rescue())
        .await;

    let args = fixture.claude.args(1);
    let mode = args
        .iter()
        .position(|arg| arg == "--permission-mode")
        .expect("a permission mode");
    assert_eq!(args[mode + 1], "plan");
    assert_eq!(
        fixture.claude.cwd(1).canonicalize().unwrap(),
        fixture.harness.workspace_dir().canonicalize().unwrap()
    );
    assert_eq!(fixture.claude.action_id(1), "", "no action attempt id");
    assert_eq!(
        fixture.events().len(),
        before,
        "the invoker itself records nothing: no ActionStarted, no session"
    );
    let recorded = fixture
        .harness
        .store()
        .conversation_store(&fixture.execution_id)
        .recorded_attempt_ids()
        .expect("list the conversations");
    assert!(
        recorded.is_empty(),
        "no conversation is written: {recorded:?}"
    );
    let invoker = fixture.invoker("claude-code");
    let scratch = invoker.scratch_dir(&fixture.execution_id);
    let made: Vec<_> = fs::read_dir(&scratch)
        .expect("the scratch directory holds the context files")
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(made, ["context"], "only the context directory is made");
    let context = invoker.context_dir(&fixture.execution_id);
    assert!(
        args.windows(2)
            .any(|pair| pair[0] == "--add-dir" && Path::new(&pair[1]) == context),
        "claude may read its context files: {args:?}"
    );
}

/// AE4: every invocation replaces the context files of the one before.
#[tokio::test]
async fn an_invocation_replaces_the_context_files_of_the_one_before() {
    let fixture = Fixture::new();
    fixture.claude.answers(&claude_answer(CHOOSE_DONE));
    let invoker = fixture.invoker("claude-code");
    let context = invoker.context_dir(&fixture.execution_id);
    fs::create_dir_all(context.join("conversations")).unwrap();
    fs::write(context.join("conversations/001-old-attempt.md"), "old").unwrap();

    answered(
        invoker.invoke_once(&fixture.rescue()).await,
        ConductorPurpose::ChooseOutput,
    );

    assert!(!context.join("conversations").exists());
    let workflow = fs::read_to_string(context.join("workflow.yaml")).unwrap();
    assert!(workflow.contains("name: two-steps"), "{workflow}");
    let prompt = fixture.claude.args(1).last().cloned().unwrap();
    assert!(
        prompt.contains(&format!("`{}`", context.join("workflow.yaml").display())),
        "{prompt}"
    );
}

/// Each attempt's conversation is copied from its record into a file of its
/// own when the files are written; an attempt without a record has no file.
#[tokio::test]
async fn a_recorded_conversation_reaches_its_context_file_whole() {
    let fixture = Fixture::new();
    fixture.claude.answers(&claude_answer(CHOOSE_DONE));
    let store = fixture.harness.store();
    for attempt in ["attempt-recorded", "attempt-unrecorded"] {
        store
            .event_log(&fixture.execution_id)
            .append_next(
                &fixture.execution_id,
                EventData::ActionStarted {
                    action_execution_id: attempt.to_string(),
                    state_id: "first".to_string(),
                    action_type: "agent".to_string(),
                    decision_by: None,
                },
            )
            .unwrap();
    }
    let mut writer = store
        .conversation_store(&fixture.execution_id)
        .writer("attempt-recorded")
        .unwrap();
    writer
        .append_narsor("prompt: write the parser", &[])
        .unwrap();
    let long_line = "tool output ".repeat(50_000);
    writer
        .append(ConversationSource::Stdout, long_line.as_bytes(), &[])
        .unwrap();
    writer.finish().unwrap();
    let invoker = fixture.invoker("claude-code");

    answered(
        invoker.invoke_once(&fixture.rescue()).await,
        ConductorPurpose::ChooseOutput,
    );

    let conversations = invoker
        .context_dir(&fixture.execution_id)
        .join("conversations");
    let names: Vec<_> = fs::read_dir(&conversations)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(names, ["001-first-attempt-recorded.md"]);
    let text = fs::read_to_string(conversations.join(&names[0])).unwrap();
    assert_eq!(
        text,
        format!("[narsor] prompt: write the parser\n[stdout] {long_line}\n")
    );
}

/// NARSOR-1124-001: Linux refuses a single argument over 128 KiB
/// (`MAX_ARG_STRLEN`, E2BIG), and a long task's snapshot grows past that.
/// The prompt then travels on stdin, and the conductor still answers.
#[tokio::test]
async fn a_prompt_too_long_for_one_argument_reaches_claude_on_stdin() {
    let fixture = Fixture::new();
    fixture.claude.answers(&claude_answer(CHOOSE_DONE));
    let marker = "x".repeat(200 * 1024);
    let invocation = Invocation {
        request: fixture
            .rescue()
            .request
            .with_payload(json!({ "outputs": marker })),
        ..fixture.rescue()
    };

    let outcome = fixture
        .invoker("claude-code")
        .invoke_once(&invocation)
        .await;

    answered(outcome, ConductorPurpose::ChooseOutput);
    assert!(fixture.claude.stdin(1).contains(&marker));
    assert!(
        fixture
            .claude
            .args(1)
            .iter()
            .all(|arg| arg.len() < 128 * 1024),
        "no argument may reach the kernel's per-argument limit"
    );
}

/// AE6: with two repositories the conductor starts in the directory holding
/// both, and its prompt lists each as read-only.
#[tokio::test]
async fn the_conductor_opens_every_repository_read_only() {
    let fixture = Fixture::new_multi_repository();
    fixture.claude.answers(&claude_answer(CHOOSE_DONE));

    fixture
        .invoker("claude-code")
        .invoke_once(&fixture.rescue())
        .await;

    let args = fixture.claude.args(1);
    let root = fixture.harness.workspace_dir();
    assert_eq!(
        fixture.claude.cwd(1).canonicalize().unwrap(),
        root.canonicalize().unwrap()
    );
    let mode = args
        .iter()
        .position(|arg| arg == "--permission-mode")
        .unwrap();
    assert_eq!(args[mode + 1], "plan");
    let prompt = args.last().unwrap();
    for name in ["code", "docs"] {
        let path = root.join(name);
        assert!(
            prompt.contains(&format!("  - {name} ({})", path.display())),
            "{prompt}"
        );
    }
    assert!(prompt.contains("all read-only"), "{prompt}");
}

#[tokio::test]
async fn codex_runs_in_its_read_only_sandbox() {
    let fixture = Fixture::new();
    fixture.codex.answers(&codex_answer(CHOOSE_DONE));

    let outcome = fixture
        .invoker("codex")
        .invoke_once(&fixture.rescue())
        .await;
    answered(outcome, ConductorPurpose::ChooseOutput);

    let args = fixture.codex.args(1);
    let sandbox = args
        .iter()
        .position(|arg| arg == "--sandbox")
        .expect("a sandbox");
    assert_eq!(args[sandbox + 1], "read-only");
}

#[tokio::test]
async fn opencode_runs_in_an_empty_scratch_directory_and_is_shown_the_artifacts() {
    let fixture = Fixture::new();
    fixture.opencode.answers(&opencode_answer(CHOOSE_DONE));

    // An artifact of the workflow, in the workspace the conductor cannot see.
    fs::write(
        fixture.harness.workspace_dir().join("plan.md"),
        "# The plan\n\nUnit 1: write the parser.\n",
    )
    .expect("write the plan");
    let store = fixture.harness.store();
    let mut execution = store
        .load_execution(&fixture.execution_id)
        .expect("load the execution");
    execution.context.artifacts.insert(
        "plan".to_string(),
        ArtifactReference {
            id: "plan".to_string(),
            name: Some("plan".to_string()),
            location: "plan.md".to_string(),
            metadata: Value::Null,
        },
    );
    store
        .save_execution(&execution)
        .expect("save the execution");

    // Whatever an earlier invocation left in the scratch directory is gone.
    let invoker = fixture.invoker("opencode");
    let scratch = invoker.scratch_dir(&fixture.execution_id);
    fs::create_dir_all(&scratch).expect("create the scratch directory");
    fs::write(scratch.join("leftover.txt"), "old").expect("write a leftover");

    let outcome = invoker.invoke_once(&fixture.rescue()).await;
    answered(outcome, ConductorPurpose::ChooseOutput);

    assert_eq!(
        fixture.opencode.cwd(1).canonicalize().unwrap(),
        scratch.canonicalize().unwrap()
    );
    assert_eq!(
        scratch,
        fixture
            .work_dir()
            .join("tasks")
            .join(&fixture.execution_id)
            .join("conductor/scratch")
    );
    assert!(!scratch.join("leftover.txt").exists());

    let args = fixture.opencode.args(1);
    assert!(!args.contains(&"--auto".to_string()), "never auto-approved");
    let prompt = args.last().expect("the prompt");
    let plan = invoker
        .context_dir(&fixture.execution_id)
        .join("artifacts/001-plan");
    assert!(
        prompt.contains(&format!("`{}`", plan.display())),
        "{prompt}"
    );
    assert!(prompt.contains("a scratch directory"), "{prompt}");
    assert!(fs::read_to_string(plan)
        .unwrap()
        .contains("Unit 1: write the parser."));
}

#[tokio::test]
async fn a_sandboxed_conductor_is_not_shown_the_artifact_files() {
    let fixture = Fixture::new();
    fixture.claude.answers(&claude_answer(CHOOSE_DONE));
    fs::write(
        fixture.harness.workspace_dir().join("plan.md"),
        "Unit 1: write the parser.",
    )
    .expect("write the plan");
    let store = fixture.harness.store();
    let mut execution = store.load_execution(&fixture.execution_id).unwrap();
    execution.context.artifacts.insert(
        "plan".to_string(),
        ArtifactReference {
            id: "plan".to_string(),
            name: None,
            location: "plan.md".to_string(),
            metadata: Value::Null,
        },
    );
    store.save_execution(&execution).unwrap();

    fixture
        .invoker("claude-code")
        .invoke_once(&fixture.rescue())
        .await;

    let prompt = fixture.claude.args(1).last().cloned().unwrap();
    assert!(!prompt.contains("Unit 1: write the parser."));
    assert!(!prompt.contains("artifacts/"), "{prompt}");
    assert!(prompt.contains("opened read-only"));
    assert!(prompt.contains("workflow.yaml"), "the pinned definition");
}

#[tokio::test]
async fn the_harness_is_taken_from_the_selector_at_every_invocation() {
    let fixture = Fixture::new();
    fixture.claude.answers(&claude_answer(CHOOSE_DONE));
    fixture.opencode.answers(&opencode_answer(CHOOSE_DONE));
    let selector = Arc::new(
        DefaultHarnessSelector::load(
            narsor_engine::persistence::ServerStatePaths::new(
                fixture.harness.store().paths().root(),
            ),
            vec![
                "claude-code".to_string(),
                "codex".to_string(),
                "opencode".to_string(),
            ],
            "claude-code",
        )
        .await
        .expect("load the selector"),
    );
    let invoker = fixture
        .invoker("codex")
        .with_default_harness_source(selector.clone());

    invoker.invoke_once(&fixture.rescue()).await;
    selector.set("opencode").await.expect("switch the default");
    invoker.invoke_once(&fixture.rescue()).await;

    assert_eq!(fixture.claude.calls(), 1);
    assert_eq!(fixture.opencode.calls(), 1);
    assert_eq!(fixture.codex.calls(), 0);
}

/// A task runner has no selector: its conductor runs on the live harness
/// the control plane last handed it (U7), read at every invocation, and the
/// same handle answers the Engine's default for harnessless actions.
#[tokio::test]
async fn a_runners_live_harness_is_read_at_every_invocation() {
    let fixture = Fixture::new();
    fixture.claude.answers(&claude_answer(CHOOSE_DONE));
    fixture.opencode.answers(&opencode_answer(CHOOSE_DONE));
    let live = Arc::new(LiveHarness::new("claude-code"));
    let invoker = fixture
        .invoker("codex")
        .with_default_harness_source(live.clone());

    invoker.invoke_once(&fixture.rescue()).await;
    live.set("opencode");
    assert_eq!(live.current_harness(), "opencode");
    invoker.invoke_once(&fixture.rescue()).await;

    assert_eq!(fixture.claude.calls(), 1);
    assert_eq!(fixture.opencode.calls(), 1);
    assert_eq!(fixture.codex.calls(), 0);
}

#[tokio::test]
async fn an_answer_without_json_fails() {
    let fixture = Fixture::new();
    fixture
        .claude
        .answers(&claude_answer("I think the agent is done."));

    let error = failed(
        fixture
            .invoker("claude-code")
            .invoke_once(&fixture.rescue())
            .await,
    );
    assert!(error.contains("no JSON object"), "{error}");
}

#[tokio::test]
async fn an_answer_off_the_schema_fails() {
    let fixture = Fixture::new();
    fixture.claude.answers(&claude_answer(
        r#"{"decision": "choose_output", "confidence": "high"}"#,
    ));

    let error = failed(
        fixture
            .invoker("claude-code")
            .invoke_once(&fixture.rescue())
            .await,
    );
    assert!(error.contains("label"), "{error}");
}

#[tokio::test]
async fn a_decision_the_purpose_does_not_allow_fails() {
    let fixture = Fixture::new();
    // A diagnosis may never choose the way on (R23).
    fixture.claude.answers(&claude_answer(CHOOSE_DONE));
    let invocation = fixture.invocation(
        ConductorTrigger::StepFailure,
        ConductorPurpose::DiagnoseFailure,
    );

    let error = failed(
        fixture
            .invoker("claude-code")
            .invoke_once(&invocation)
            .await,
    );
    assert!(error.contains("not allowed"), "{error}");
    assert!(error.contains("diagnose_failure"), "{error}");
}

#[tokio::test]
async fn a_process_error_and_a_timeout_fail() {
    let fixture = Fixture::new();
    fixture.claude.fails(1, "authentication failed");
    let error = failed(
        fixture
            .invoker("claude-code")
            .invoke_once(&fixture.rescue())
            .await,
    );
    assert!(error.contains("authentication failed"), "{error}");

    let fixture = Fixture::new();
    fixture
        .claude
        .answers(&claude_answer(CHOOSE_DONE))
        .sleeps(5);
    let error = failed(
        fixture
            .invoker("claude-code")
            .with_timeout(Duration::from_millis(300))
            .invoke_once(&fixture.rescue())
            .await,
    );
    assert!(error.contains("still running"), "{error}");
}

// ---------------------------------------------------------------------------
// The one repeat (R24), through the actor
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_failed_automatic_invocation_is_repeated_once_and_the_repeat_answers() {
    let fixture = Fixture::new();
    fixture
        .claude
        .fails_on_call(1, 1, "authentication failed")
        .answers_on_call(2, &claude_answer(CHOOSE_DONE));
    let registry = ConductorRegistry::new(
        Arc::clone(&fixture.engine),
        Arc::new(fixture.invoker("claude-code")),
    );
    let actor = registry.actor(&fixture.execution_id).expect("the actor");

    let outcome = actor
        .invoke(
            QueuedRequest::new(
                ConductorTrigger::OutputRescue,
                ConductorPurpose::ChooseOutput,
            )
            .with_episode("episode-1"),
        )
        .await
        .expect("invoke");

    let response = answered(outcome, ConductorPurpose::ChooseOutput);
    assert_eq!(response.kind(), DecisionKind::ChooseOutput);
    assert_eq!(fixture.claude.calls(), 2, "one repeat");

    let events = fixture.events();
    assert_eq!(started_count(&events), 2);
    assert_eq!(
        finished_outcomes(&events),
        vec![ConductorOutcome::Failed, ConductorOutcome::Completed]
    );
    let state = actor.state();
    assert_eq!(state.attempts("episode-1"), 2, "both tries were counted");
    assert!(state.pending.is_none());
    assert!(state.queue.is_empty());
}

#[tokio::test]
async fn two_failures_are_a_conductor_failure_and_raise_no_further_invocation() {
    let fixture = Fixture::new();
    fixture.claude.fails(1, "authentication failed");
    let registry = ConductorRegistry::new(
        Arc::clone(&fixture.engine),
        Arc::new(fixture.invoker("claude-code")),
    );
    let actor = registry.actor(&fixture.execution_id).expect("the actor");

    let outcome = actor
        .invoke(
            QueuedRequest::new(
                ConductorTrigger::StepFailure,
                ConductorPurpose::DiagnoseFailure,
            )
            .with_episode("episode-1"),
        )
        .await
        .expect("invoke");
    let error = failed(outcome);
    assert!(error.contains("authentication failed"), "{error}");

    // Nothing is queued in its wake (R25).
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(fixture.claude.calls(), 2);
    let events = fixture.events();
    assert_eq!(started_count(&events), 2);
    assert_eq!(
        finished_outcomes(&events),
        vec![ConductorOutcome::Failed, ConductorOutcome::Failed]
    );
    assert_eq!(actor.queued(), 0);
    let state = actor.state();
    assert!(state.queue.is_empty());
    assert!(state.pending.is_none());
}

#[tokio::test]
async fn an_episode_whose_repeat_was_already_counted_is_not_repeated_again() {
    let fixture = Fixture::new();
    fixture.claude.fails(1, "authentication failed");
    let registry = ConductorRegistry::new(
        Arc::clone(&fixture.engine),
        Arc::new(fixture.invoker("claude-code")),
    );
    let actor = registry.actor(&fixture.execution_id).expect("the actor");
    // A restart cut the first try short: it was counted, it did not end.
    actor
        .update_state(|state| {
            state.invocation_attempts.insert("episode-1".to_string(), 1);
        })
        .expect("count the first try");

    let outcome = actor
        .invoke(
            QueuedRequest::new(
                ConductorTrigger::OutputRescue,
                ConductorPurpose::ChooseOutput,
            )
            .with_episode("episode-1"),
        )
        .await
        .expect("invoke");

    failed(outcome);
    assert_eq!(fixture.claude.calls(), 1, "the repeat was this try");
    assert_eq!(actor.state().attempts("episode-1"), 2);
}

#[tokio::test]
async fn a_failed_chat_reply_is_one_error_entry_and_no_repeat() {
    let fixture = Fixture::new();
    fixture.claude.fails(1, "authentication failed");
    let registry = ConductorRegistry::new(
        Arc::clone(&fixture.engine),
        Arc::new(fixture.invoker("claude-code")),
    );
    let actor = registry.actor(&fixture.execution_id).expect("the actor");

    let message = actor
        .post_chat(MAIN_THREAD_ID, "what is going on?")
        .expect("post");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let reply = loop {
        let chat = fixture
            .conductor_store()
            .read_chat()
            .expect("read the chat");
        if let Some(reply) = chat
            .iter()
            .find(|entry| entry.in_reply_to.as_deref() == Some(message.id.as_str()))
        {
            break reply.clone();
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the chat was never answered"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };

    assert_eq!(reply.kind, ChatEntryKind::Error);
    assert!(reply.text.contains("authentication failed"));
    assert_eq!(fixture.claude.calls(), 1, "KTD12: no repeat for a chat");
}

#[tokio::test]
async fn a_chat_reply_carries_the_conductors_message() {
    let fixture = Fixture::new();
    fixture.claude.answers(&claude_answer(
        r#"{"decision": "reply", "message": "The first step is running.",
            "proposals": [{"kind": "abort", "summary": "Stop it"}]}"#,
    ));
    let registry = ConductorRegistry::new(
        Arc::clone(&fixture.engine),
        Arc::new(fixture.invoker("claude-code")),
    );
    let actor = registry.actor(&fixture.execution_id).expect("the actor");

    let message = actor.post_chat(MAIN_THREAD_ID, "status?").expect("post");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let chat = fixture
            .conductor_store()
            .read_chat()
            .expect("read the chat");
        if let Some(reply) = chat
            .iter()
            .find(|entry| entry.in_reply_to.as_deref() == Some(message.id.as_str()))
        {
            assert_eq!(reply.kind, ChatEntryKind::Message);
            assert_eq!(reply.text, "The first step is running.");
            break;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let prompt = fixture.claude.args(1).last().cloned().unwrap();
    assert!(prompt.contains("status?"), "the message answered is shown");
}

// ---------------------------------------------------------------------------
// Chat threads continue in their harness session
// ---------------------------------------------------------------------------

/// A Claude Code `result` line replying `message` in the session `session`.
fn claude_reply_in_session(message: &str, session: &str) -> String {
    format!(
        "{}\n",
        json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "session_id": session,
            "result": json!({ "decision": "reply", "message": message }).to_string(),
        })
    )
}

/// Waits for the entry that answers `message`.
async fn reply_to(fixture: &Fixture, message: &ChatEntry) -> ChatEntry {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let chat = fixture
            .conductor_store()
            .read_chat()
            .expect("read the chat");
        if let Some(reply) = chat
            .iter()
            .find(|entry| entry.in_reply_to.as_deref() == Some(message.id.as_str()))
        {
            return reply.clone();
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the chat was never answered"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn resumed_session(args: &[String]) -> Option<&str> {
    args.iter()
        .position(|arg| arg == "--resume")
        .map(|index| args[index + 1].as_str())
}

fn session_of(fixture: &Fixture, thread_id: &str) -> Option<String> {
    fixture
        .conductor_store()
        .thread(thread_id)
        .expect("load the thread")
        .expect("the thread exists")
        .session_id
}

/// The `chat.md` of the conductor's last run; empty when it was shown no
/// chat.
fn last_context_chat(fixture: &Fixture) -> String {
    fs::read_to_string(
        fixture
            .invoker("claude-code")
            .context_dir(&fixture.execution_id)
            .join("chat.md"),
    )
    .unwrap_or_default()
}

/// The next message resumes the session, and is shown only what the
/// thread gained since the session last ran — here a decision the
/// conductor wrote between the two messages — not what the session holds.
#[tokio::test]
async fn the_next_message_of_a_thread_resumes_the_session_of_its_last_answer() {
    let fixture = Fixture::new();
    fixture
        .claude
        .answers_on_call(1, &claude_reply_in_session("First answer.", "session-1"))
        .answers_on_call(2, &claude_reply_in_session("Second answer.", "session-2"));
    let registry = ConductorRegistry::new(
        Arc::clone(&fixture.engine),
        Arc::new(fixture.invoker("claude-code")),
    );
    let actor = registry.actor(&fixture.execution_id).expect("the actor");

    let first = actor
        .post_chat(MAIN_THREAD_ID, "what runs now?")
        .expect("post");
    let first_reply = reply_to(&fixture, &first).await;
    let decision = actor
        .append_chat(ChatEntry::new(
            ChatAuthor::Conductor,
            ChatEntryKind::Decision,
            "Chose the output 'done' of the gate",
        ))
        .expect("append the decision");
    let second = actor
        .post_chat(MAIN_THREAD_ID, "and after it?")
        .expect("post");
    let second_reply = finished_turn(&fixture, &actor, &second).await;

    assert_eq!(resumed_session(&fixture.claude.args(1)), None);
    assert_eq!(resumed_session(&fixture.claude.args(2)), Some("session-1"));
    assert_eq!(second_reply.text, "Second answer.");
    let chat = last_context_chat(&fixture);
    assert!(chat.contains("Chose the output 'done'"), "{chat}");
    assert!(
        !chat.contains("what runs now?") && !chat.contains("First answer."),
        "{chat}"
    );
    assert_eq!(
        session_of(&fixture, MAIN_THREAD_ID).as_deref(),
        Some("session-2")
    );
    assert_eq!(
        fixture
            .conductor_store()
            .read_chat_thread(MAIN_THREAD_ID, 0)
            .expect("read the thread"),
        vec![first, first_reply, decision, second, second_reply]
    );
}

/// Waits for the entry that answers `message`, and for the actor to finish
/// the turn: it writes the answer and keeps the thread's session under one
/// lock, which `state` waits for.
async fn finished_turn(
    fixture: &Fixture,
    actor: &ConductorActor,
    message: &ChatEntry,
) -> ChatEntry {
    let reply = reply_to(fixture, message).await;
    actor.state();
    reply
}

/// A resumed run that the harness ran to no answer — past its time limit,
/// or inside its session on too many turns — is not run again: only a
/// harness that refused the session earns the fresh run. The thread keeps
/// its session.
#[tokio::test]
async fn a_resumed_run_that_fails_in_its_session_is_not_run_again() {
    let max_turns = format!(
        "{}\n",
        json!({
            "type": "result",
            "subtype": "error_max_turns",
            "is_error": true,
            "session_id": "session-1",
            "result": "",
        })
    );
    let cases = [
        (
            claude_reply_in_session("Too late.", "session-1"),
            Some(5),
            Duration::from_millis(300),
            "still running",
        ),
        (max_turns, None, Duration::from_secs(60), "error_max_turns"),
    ];
    for (stdout, sleep, timeout, error) in cases {
        let fixture = Fixture::new();
        fixture.claude.answers(&stdout);
        if let Some(seconds) = sleep {
            fixture.claude.sleeps(seconds);
        }
        let registry = ConductorRegistry::new(
            Arc::clone(&fixture.engine),
            Arc::new(fixture.invoker("claude-code").with_timeout(timeout)),
        );
        let actor = registry.actor(&fixture.execution_id).expect("the actor");
        fixture
            .conductor_store()
            .set_thread_session(MAIN_THREAD_ID, Some("session-1"))
            .expect("save the session");

        let message = actor.post_chat(MAIN_THREAD_ID, "go on").expect("post");
        let reply = finished_turn(&fixture, &actor, &message).await;

        assert_eq!(reply.kind, ChatEntryKind::Error, "{error}");
        assert!(reply.text.contains(error), "{}", reply.text);
        assert_eq!(fixture.claude.calls(), 1, "{error}");
        assert_eq!(
            resumed_session(&fixture.claude.args(1)),
            Some("session-1"),
            "{error}"
        );
        assert_eq!(
            session_of(&fixture, MAIN_THREAD_ID).as_deref(),
            Some("session-1"),
            "{error}"
        );
    }
}

/// A resumed run the harness refused is answered by a fresh run. The
/// thread forgets its session when the harness said it has no such
/// conversation, and the fresh run's session replaces it when there is
/// one; a run that only failed to start, followed by a fresh run that
/// failed too, keeps the session for the next message.
#[tokio::test]
async fn a_refused_session_is_forgotten_only_when_the_harness_says_it_is_gone() {
    const GONE: &str = "No conversation found with session ID: stored";
    const NOT_STARTED: &str = "connection reset by peer";
    let cases = [
        // (the resumed run's failure, the fresh run answers, the session after)
        (GONE, false, None),
        (GONE, true, Some("session-new")),
        (NOT_STARTED, false, Some("stored")),
        (NOT_STARTED, true, Some("session-new")),
    ];
    for (refusal, fresh_answers, session_after) in cases {
        let case = format!("{refusal} / the fresh run answers: {fresh_answers}");
        let fixture = Fixture::new();
        fixture.claude.fails_on_call(1, 1, refusal);
        if fresh_answers {
            fixture
                .claude
                .answers_on_call(2, &claude_reply_in_session("Fresh answer.", "session-new"));
        } else {
            fixture.claude.fails_on_call(2, 1, "authentication failed");
        }
        let registry = ConductorRegistry::new(
            Arc::clone(&fixture.engine),
            Arc::new(fixture.invoker("claude-code")),
        );
        let actor = registry.actor(&fixture.execution_id).expect("the actor");
        fixture
            .conductor_store()
            .set_thread_session(MAIN_THREAD_ID, Some("stored"))
            .expect("save the session");

        let message = actor
            .post_chat(MAIN_THREAD_ID, "still there?")
            .expect("post");
        let reply = finished_turn(&fixture, &actor, &message).await;

        let expected_kind = if fresh_answers {
            ChatEntryKind::Message
        } else {
            ChatEntryKind::Error
        };
        assert_eq!(reply.kind, expected_kind, "{case}");
        assert_eq!(fixture.claude.calls(), 2, "{case}");
        assert_eq!(
            resumed_session(&fixture.claude.args(1)),
            Some("stored"),
            "{case}"
        );
        assert_eq!(resumed_session(&fixture.claude.args(2)), None, "{case}");
        assert_eq!(
            session_of(&fixture, MAIN_THREAD_ID).as_deref(),
            session_after,
            "{case}"
        );
    }
}

/// What was written in the thread while the last answer was being produced
/// sits before that answer in the chat, yet the session never saw it: the
/// next resumed run is shown it, and still not what the session holds.
#[tokio::test]
async fn entries_written_while_the_last_answer_was_produced_reach_the_resumed_run() {
    let fixture = Fixture::new();
    fixture
        .claude
        .answers(&claude_reply_in_session("Second answer.", "session-2"));
    let store = fixture.conductor_store();
    let first = store
        .append_chat(ChatEntry::new(
            ChatAuthor::Operator,
            ChatEntryKind::Message,
            "what runs now?",
        ))
        .expect("append the message");
    store
        .append_chat(ChatEntry::new(
            ChatAuthor::Conductor,
            ChatEntryKind::Decision,
            "Undid the choice of the output 'done'",
        ))
        .expect("append the undo");
    store
        .append_chat(
            ChatEntry::new(
                ChatAuthor::Conductor,
                ChatEntryKind::Message,
                "First answer.",
            )
            .replying_to(&first.id),
        )
        .expect("append the answer");
    store
        .set_thread_session(MAIN_THREAD_ID, Some("session-1"))
        .expect("save the session");
    let registry = ConductorRegistry::new(
        Arc::clone(&fixture.engine),
        Arc::new(fixture.invoker("claude-code")),
    );
    let actor = registry.actor(&fixture.execution_id).expect("the actor");

    let second = actor
        .post_chat(MAIN_THREAD_ID, "and after it?")
        .expect("post");
    reply_to(&fixture, &second).await;

    assert_eq!(resumed_session(&fixture.claude.args(1)), Some("session-1"));
    let chat = last_context_chat(&fixture);
    assert!(chat.contains("Undid the choice"), "{chat}");
    assert!(
        !chat.contains("what runs now?") && !chat.contains("First answer."),
        "{chat}"
    );
}

#[tokio::test]
async fn a_rejected_session_is_answered_by_a_fresh_run_that_sees_the_thread() {
    let fixture = Fixture::new();
    fixture
        .claude
        .fails_on_call(1, 1, "No conversation found with session ID: gone")
        .answers_on_call(2, &claude_reply_in_session("Fresh answer.", "session-new"));
    let registry = ConductorRegistry::new(
        Arc::clone(&fixture.engine),
        Arc::new(fixture.invoker("claude-code")),
    );
    let actor = registry.actor(&fixture.execution_id).expect("the actor");
    let thread = actor.create_thread().expect("create a thread");
    let store = fixture.conductor_store();
    let earlier = store
        .append_chat(
            ChatEntry::new(
                ChatAuthor::Operator,
                ChatEntryKind::Message,
                "earlier question",
            )
            .in_thread(&thread.id),
        )
        .expect("append");
    store
        .append_chat(
            ChatEntry::new(
                ChatAuthor::Conductor,
                ChatEntryKind::Message,
                "earlier answer",
            )
            .replying_to(&earlier.id)
            .in_thread(&thread.id),
        )
        .expect("append");
    store
        .set_thread_session(&thread.id, Some("gone"))
        .expect("save the session");

    let message = actor.post_chat(&thread.id, "still there?").expect("post");
    let reply = finished_turn(&fixture, &actor, &message).await;

    assert_eq!(reply.kind, ChatEntryKind::Message);
    assert_eq!(reply.text, "Fresh answer.");
    assert_eq!(fixture.claude.calls(), 2);
    assert_eq!(resumed_session(&fixture.claude.args(1)), Some("gone"));
    assert_eq!(resumed_session(&fixture.claude.args(2)), None);
    let chat = fs::read_to_string(
        fixture
            .invoker("claude-code")
            .context_dir(&fixture.execution_id)
            .join("chat.md"),
    )
    .expect("the fresh run has the thread in its context");
    assert!(
        chat.contains("earlier question") && chat.contains("earlier answer"),
        "{chat}"
    );
    assert_eq!(
        session_of(&fixture, &thread.id).as_deref(),
        Some("session-new")
    );
    assert_eq!(
        store.read_chat_thread(&thread.id, 0).expect("read").len(),
        4,
        "the thread keeps its history"
    );
}

#[tokio::test]
async fn work_other_than_chat_neither_resumes_nor_replaces_a_thread_session() {
    let fixture = Fixture::new();
    fixture
        .claude
        .answers_on_call(1, &claude_reply_in_session("First answer.", "chat-session"))
        .answers_on_call(
            2,
            &claude_answer(
                r#"{"decision": "title", "title": "Fix the build", "confidence": "high"}"#,
            ),
        )
        .answers_on_call(
            3,
            &claude_reply_in_session("Second answer.", "chat-session"),
        );
    let registry = ConductorRegistry::new(
        Arc::clone(&fixture.engine),
        Arc::new(fixture.invoker("claude-code")),
    );
    let actor = registry.actor(&fixture.execution_id).expect("the actor");

    let first = actor.post_chat(MAIN_THREAD_ID, "status?").expect("post");
    reply_to(&fixture, &first).await;
    actor
        .invoke(QueuedRequest::new(
            ConductorTrigger::Title,
            ConductorPurpose::GenerateTitle,
        ))
        .await
        .expect("the title is generated");
    let second = actor.post_chat(MAIN_THREAD_ID, "and now?").expect("post");
    reply_to(&fixture, &second).await;

    assert_eq!(resumed_session(&fixture.claude.args(2)), None);
    assert_eq!(
        resumed_session(&fixture.claude.args(3)),
        Some("chat-session")
    );
}

/// A turn on a harness that cannot continue a session is shown the thread's
/// history instead, and leaves no session behind: when the harness is
/// switched back, the next turn starts fresh rather than continue a session
/// that missed the turns in between.
#[tokio::test]
async fn a_harness_that_cannot_resume_gets_the_thread_history_instead() {
    let fixture = Fixture::new();
    fixture
        .claude
        .answers(&claude_reply_in_session("In session.", "session-1"));
    fixture.opencode.answers(&opencode_answer(
        r#"{"decision": "reply", "message": "Here it is."}"#,
    ));
    let live = Arc::new(LiveHarness::new("claude-code"));
    let registry = ConductorRegistry::new(
        Arc::clone(&fixture.engine),
        Arc::new(
            fixture
                .invoker("claude-code")
                .with_default_harness_source(live.clone()),
        ),
    );
    let actor = registry.actor(&fixture.execution_id).expect("the actor");
    let thread = actor.create_thread().expect("create a thread");
    let other = actor.create_thread().expect("create another thread");
    fixture
        .conductor_store()
        .append_chat(
            ChatEntry::new(
                ChatAuthor::Operator,
                ChatEntryKind::Message,
                "in another thread",
            )
            .in_thread(&other.id),
        )
        .expect("append");

    let first = actor.post_chat(&thread.id, "in this thread").expect("post");
    reply_to(&fixture, &first).await;
    live.set("opencode");
    let second = actor.post_chat(&thread.id, "go on").expect("post");
    reply_to(&fixture, &second).await;
    live.set("claude-code");
    let third = actor.post_chat(&thread.id, "and now?").expect("post");
    reply_to(&fixture, &third).await;

    let chat = fs::read_to_string(
        fixture
            .invoker("opencode")
            .context_dir(&fixture.execution_id)
            .join("chat.md"),
    )
    .expect("the thread is in the context");
    assert!(chat.contains("in this thread"), "{chat}");
    assert!(!chat.contains("in another thread"), "{chat}");
    assert_eq!(fixture.claude.calls(), 2);
    assert_eq!(resumed_session(&fixture.claude.args(2)), None);
}

/// Two messages sent before the first is answered: the run for the second
/// is shown the conductor's answer to the first, although that answer was
/// written after the second message.
#[tokio::test]
async fn a_message_sent_before_the_last_answer_is_shown_that_answer() {
    let fixture = Fixture::new();
    fixture
        .opencode
        .answers_on_call(
            1,
            &opencode_answer(r#"{"decision": "reply", "message": "The first answer."}"#),
        )
        .answers_on_call(
            2,
            &opencode_answer(r#"{"decision": "reply", "message": "The second answer."}"#),
        )
        .sleeps(1);
    let registry = ConductorRegistry::new(
        Arc::clone(&fixture.engine),
        Arc::new(fixture.invoker("opencode")),
    );
    let actor = registry.actor(&fixture.execution_id).expect("the actor");

    let first = actor.post_chat(MAIN_THREAD_ID, "first?").expect("post");
    let second = actor.post_chat(MAIN_THREAD_ID, "second?").expect("post");
    let first_reply = reply_to(&fixture, &first).await;
    reply_to(&fixture, &second).await;

    assert!(first_reply.sequence > second.sequence);
    let chat = last_context_chat(&fixture);
    assert!(chat.contains("The first answer."), "{chat}");
}

// ---------------------------------------------------------------------------
// The answer as a JSON Schema (U5)
// ---------------------------------------------------------------------------

/// A Claude Code `result` line with `structured_output`, as
/// `claude --json-schema` prints it.
fn claude_structured_answer(text: &str, structured: Value) -> String {
    format!(
        "{}\n",
        json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "session_id": "conductor-session",
            "result": text,
            "structured_output": structured,
        })
    )
}

/// The schema passed with `--json-schema`, and where the flag stands.
fn json_schema_arg(args: &[String]) -> (usize, Value) {
    let flag = args
        .iter()
        .position(|arg| arg == "--json-schema")
        .unwrap_or_else(|| panic!("no --json-schema in {args:?}"));
    let schema = serde_json::from_str(&args[flag + 1]).expect("the schema is JSON");
    (flag, schema)
}

#[tokio::test]
async fn a_claude_conductor_gets_the_schema_of_its_purpose() {
    let fixture = Fixture::new();
    fixture.claude.answers(&claude_answer(CHOOSE_DONE));
    fixture
        .invoker("claude-code")
        .invoke_once(&fixture.rescue())
        .await;
    fixture.claude.answers_on_call(
        2,
        &claude_answer(r#"{"decision": "diagnose", "diagnosis": "The disk is full."}"#),
    );
    fixture
        .invoker("claude-code")
        .invoke_once(&fixture.invocation(
            ConductorTrigger::StepFailure,
            ConductorPurpose::DiagnoseFailure,
        ))
        .await;

    let rescue_args = fixture.claude.args(1);
    let (flag, rescue) = json_schema_arg(&rescue_args);
    let mode = rescue_args
        .iter()
        .position(|arg| arg == "--permission-mode")
        .expect("a permission mode");
    assert!(flag < mode, "{rescue_args:?}");
    assert_eq!(rescue["type"], "object");
    assert_eq!(rescue["required"], json!(["decision"]));
    assert_eq!(rescue["additionalProperties"], false);
    assert!(rescue.get("anyOf").is_none(), "{rescue}");
    assert_eq!(
        rescue["properties"]["decision"]["enum"],
        json!(["choose_output", "reprompt", "escalate"])
    );
    for field in ["label", "variables", "artifacts", "prompt"] {
        assert!(
            rescue["properties"].get(field).is_some(),
            "{field}: {rescue}"
        );
    }
    assert!(rescue["properties"].get("data").is_none(), "{rescue}");
    assert!(
        rescue["properties"].get("proposals").is_none(),
        "a label rescue proposes nothing: {rescue}"
    );

    let (_, diagnosis) = json_schema_arg(&fixture.claude.args(2));
    assert_eq!(
        diagnosis["properties"]["decision"]["enum"],
        json!(["diagnose", "retry"])
    );
    assert!(
        diagnosis["properties"].get("proposals").is_some(),
        "{diagnosis}"
    );
    assert!(
        diagnosis["properties"].get("label").is_none(),
        "{diagnosis}"
    );
}

#[tokio::test]
async fn a_claude_conductors_answer_is_read_from_its_structured_output() {
    let fixture = Fixture::new();
    fixture.claude.answers(&claude_structured_answer(
        "The agent finished the work.",
        json!({
            "decision": "choose_output",
            "label": "done",
            "artifacts": { "report": "docs/report.md" },
            "confidence": "high",
            "rationale": "The conversation ends with the work finished.",
        }),
    ));

    let outcome = fixture
        .invoker("claude-code")
        .invoke_once(&fixture.rescue())
        .await;
    let response = answered(outcome, ConductorPurpose::ChooseOutput);

    assert_eq!(
        response.decision,
        Decision::ChooseOutput {
            label: "done".to_string(),
            artifacts: [("report".to_string(), "docs/report.md".to_string())].into(),
            variables: Default::default(),
        }
    );
    assert_eq!(response.confidence, Confidence::High);
}

#[tokio::test]
async fn an_unusable_structured_answer_falls_back_to_the_text() {
    let fixture = Fixture::new();
    // A diagnosis may not choose an output; the text holds an allowed one.
    fixture.claude.answers(&claude_structured_answer(
        r#"{"decision": "diagnose", "diagnosis": "The disk is full."}"#,
        json!({ "decision": "choose_output", "label": "done" }),
    ));

    let outcome = fixture
        .invoker("claude-code")
        .invoke_once(&fixture.invocation(
            ConductorTrigger::StepFailure,
            ConductorPurpose::DiagnoseFailure,
        ))
        .await;
    let response = answered(outcome, ConductorPurpose::DiagnoseFailure);

    assert_eq!(response.kind(), DecisionKind::Diagnose);
}

#[tokio::test]
async fn an_opencode_conductor_gets_no_schema() {
    let fixture = Fixture::new();
    fixture.opencode.answers(&opencode_answer(CHOOSE_DONE));

    let outcome = fixture
        .invoker("opencode")
        .invoke_once(&fixture.rescue())
        .await;
    answered(outcome, ConductorPurpose::ChooseOutput);

    let args = fixture.opencode.args(1);
    assert!(
        !args
            .iter()
            .any(|arg| arg == "--json-schema" || arg.starts_with('{')),
        "{args:?}"
    );
}

// ---------------------------------------------------------------------------
// The response
// ---------------------------------------------------------------------------

/// A reading sink that keeps what it is given.
#[derive(Debug, Default)]
struct RecordedReadings(std::sync::Mutex<Vec<(String, String, UsageReading)>>);

impl ReadingSink for RecordedReadings {
    fn record(&self, execution_id: &str, attempt_id: &str, reading: UsageReading) {
        self.0
            .lock()
            .unwrap()
            .push((execution_id.to_string(), attempt_id.to_string(), reading));
    }
}

#[tokio::test]
async fn the_use_a_conductor_reports_goes_to_the_sink_as_the_conductors_own() {
    let fixture = Fixture::new();
    let line = json!({
        "type": "result",
        "subtype": "success",
        "is_error": false,
        "session_id": "conductor-session",
        "result": CHOOSE_DONE,
        "total_cost_usd": 0.05,
        "usage": { "input_tokens": 300, "output_tokens": 40 },
    });
    fixture.claude.answers(&format!("{line}\n"));
    let sink = Arc::new(RecordedReadings::default());

    let outcome = fixture
        .invoker("claude-code")
        .with_reading_sink(sink.clone())
        .invoke_once(&fixture.rescue())
        .await;
    answered(outcome, ConductorPurpose::ChooseOutput);

    let readings = sink.0.lock().unwrap();
    let [(execution_id, episode, reading)] = readings.as_slice() else {
        panic!("expected one reading, got {readings:?}");
    };
    assert_eq!(execution_id, &fixture.execution_id);
    assert_eq!(episode, "episode-1");
    assert_eq!(reading.conductor_cost_usd, Some(0.05));
    assert_eq!(reading.conductor_total.map(|total| total.input), Some(300));
    assert_eq!(reading.cost_usd, None);
    assert_eq!(reading.total, None);
}

/// A Claude Code `result` line carrying `answer`, which reports `cost` and
/// spawned `subagents`.
fn claude_answer_costing(answer: Value, cost: f64, subagents: u32) -> String {
    let line = json!({
        "type": "result",
        "subtype": "success",
        "is_error": false,
        "session_id": "conductor-session",
        "result": answer.to_string(),
        "total_cost_usd": cost,
        "usage": { "input_tokens": 300, "output_tokens": 40 },
        "subagent_stats": { "spawned": subagents, "completed": subagents },
    });
    format!("{line}\n")
}

/// An invocation without an episode: a chat reply or a title.
fn without_episode(fixture: &Fixture, id: &str, purpose: ConductorPurpose) -> Invocation {
    let trigger = match purpose {
        ConductorPurpose::GenerateTitle => ConductorTrigger::Title,
        _ => ConductorTrigger::Chat,
    };
    Invocation {
        invocation_id: id.to_string(),
        request: QueuedRequest::new(trigger, purpose),
        ..fixture.rescue()
    }
}

#[tokio::test]
async fn a_run_without_an_episode_counts_on_the_task_under_its_own_key() {
    let fixture = Fixture::new();
    let reply = json!({"decision": "reply", "message": "Hello.", "confidence": "high"});
    let title = json!({"decision": "title", "title": "Fix the login", "confidence": "high"});
    fixture
        .claude
        .answers(&claude_answer_costing(reply, 0.05, 2));
    let sink = Arc::new(RecordedReadings::default());
    let invoker = fixture
        .invoker("claude-code")
        .with_reading_sink(sink.clone());

    let chat = without_episode(&fixture, "chat-1", ConductorPurpose::ReplyToChat);
    answered(
        invoker.invoke_once(&chat).await,
        ConductorPurpose::ReplyToChat,
    );
    fixture
        .claude
        .answers(&claude_answer_costing(title, 0.01, 0));
    let titled = without_episode(&fixture, "title-1", ConductorPurpose::GenerateTitle);
    answered(
        invoker.invoke_once(&titled).await,
        ConductorPurpose::GenerateTitle,
    );

    let readings = sink.0.lock().unwrap();
    let keys: Vec<&str> = readings.iter().map(|(_, key, _)| key.as_str()).collect();
    assert_eq!(keys, ["conductor:chat-1", "conductor:title-1"]);
    let (_, _, reading) = &readings[0];
    assert_eq!(reading.conductor_cost_usd, Some(0.05));
    assert_eq!(
        reading.conductor_subagent_stats.map(|stats| stats.spawned),
        Some(2)
    );
    assert_eq!((reading.cost_usd, reading.total), (None, None));
    assert_eq!(reading.subagent_stats, None);
}

#[tokio::test]
async fn a_chat_reply_that_fails_before_any_use_report_records_nothing() {
    let fixture = Fixture::new();
    fixture.claude.fails(1, "authentication failed");
    let sink = Arc::new(RecordedReadings::default());

    let outcome = fixture
        .invoker("claude-code")
        .with_reading_sink(sink.clone())
        .invoke_once(&without_episode(
            &fixture,
            "chat-1",
            ConductorPurpose::ReplyToChat,
        ))
        .await;

    failed(outcome);
    assert!(sink.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_answer_without_a_use_report_is_still_an_answer_and_records_nothing() {
    let fixture = Fixture::new();
    fixture.claude.answers(&claude_answer(CHOOSE_DONE));
    let sink = Arc::new(RecordedReadings::default());

    let outcome = fixture
        .invoker("claude-code")
        .with_reading_sink(sink.clone())
        .invoke_once(&fixture.rescue())
        .await;

    answered(outcome, ConductorPurpose::ChooseOutput);
    assert!(sink.0.lock().unwrap().is_empty());
}

#[test]
fn a_response_without_confidence_is_low() {
    let response = ConductorResponse::parse(
        r#"Escalating. {"decision": "escalate", "rationale": "unclear"}"#,
        ConductorPurpose::ChooseOutput,
    )
    .expect("parse");
    assert_eq!(response.confidence, Confidence::Low);
    assert_eq!(response.kind(), DecisionKind::Escalate);
}

#[test]
fn the_decisions_a_purpose_allows_are_enforced() {
    let reprompt = r#"{"decision": "reprompt", "prompt": "Which label?"}"#;
    assert!(ConductorResponse::parse(reprompt, ConductorPurpose::ChooseOutput).is_ok());
    assert_eq!(
        ConductorResponse::parse(reprompt, ConductorPurpose::ChooseOutputAfterReprompt),
        Err(ResponseError::Disallowed {
            decision: DecisionKind::Reprompt,
            purpose: ConductorPurpose::ChooseOutputAfterReprompt,
        })
    );

    let retry = r#"{"decision": "retry", "note": "The network was down."}"#;
    assert!(ConductorResponse::parse(retry, ConductorPurpose::DiagnoseFailure).is_ok());
    assert!(ConductorResponse::parse(retry, ConductorPurpose::ChooseOutput).is_err());

    // A transition can be proposed after a failure, never chosen (R23).
    let proposed = r#"{"decision": "diagnose", "diagnosis": "The tests fail.",
        "proposals": [{"kind": "transition", "label": "failed"}]}"#;
    assert!(ConductorResponse::parse(proposed, ConductorPurpose::DiagnoseFailure).is_ok());
    let chosen = r#"{"decision": "choose_output", "label": "failed"}"#;
    assert!(matches!(
        ConductorResponse::parse(chosen, ConductorPurpose::DiagnoseFailure),
        Err(ResponseError::Disallowed { .. })
    ));
    let unknown = r#"{"decision": "transition", "label": "failed"}"#;
    assert!(matches!(
        ConductorResponse::parse(unknown, ConductorPurpose::DiagnoseFailure),
        Err(ResponseError::Schema(_))
    ));

    let annotate = r#"{"decision": "annotate", "summary": "Approve the plan?",
        "recommendation": "approved"}"#;
    assert!(ConductorResponse::parse(annotate, ConductorPurpose::SummarizeGate).is_ok());
    let proposing = r#"{"decision": "annotate", "summary": "Approve the plan?",
        "proposals": [{"kind": "abort"}]}"#;
    assert!(matches!(
        ConductorResponse::parse(proposing, ConductorPurpose::SummarizeGate),
        Err(ResponseError::Schema(_))
    ));

    let silent_reply = r#"{"decision": "reply"}"#;
    assert!(matches!(
        ConductorResponse::parse(silent_reply, ConductorPurpose::ReplyToChat),
        Err(ResponseError::Schema(_))
    ));
}

#[test]
fn a_response_reads_back_from_its_value() {
    let response =
        ConductorResponse::parse(CHOOSE_DONE, ConductorPurpose::ChooseOutput).expect("parse");
    let again = ConductorResponse::from_value(response.to_value(), ConductorPurpose::ChooseOutput)
        .expect("read back");
    assert_eq!(again, response);
}

// ---------------------------------------------------------------------------
// The snapshot
// ---------------------------------------------------------------------------

fn event(sequence: u64, data: EventData) -> Event {
    let mut event = Event::new("execution-1".to_string(), data, sequence);
    event.timestamp = Utc::now();
    event
}

/// A task with several states, long conversations and many events.
fn long_task(purpose: ConductorPurpose) -> SnapshotInput {
    let definition = "name: long\nstates:\n  implement:\n    prompt: Write the parser.\n  \
                      review:\n    prompt: Review it.\n";
    let events = (1..=500)
        .map(|sequence| {
            event(
                sequence,
                EventData::Error {
                    message: format!("event {sequence} {}", "x".repeat(2_000)),
                    context: Value::Null,
                },
            )
        })
        .collect();
    let conversations = (0..4)
        .map(|index| AttemptConversation {
            state_id: if index < 2 { "review" } else { "implement" }.to_string(),
            attempt_id: format!("attempt-{index}"),
            current: index >= 2,
            content: format!(
                "[stdout] attempt {index}\n{}",
                "tool output\n".repeat(20_000)
            )
            .into(),
        })
        .collect();
    SnapshotInput {
        execution_id: "execution-1".to_string(),
        workflow_id: "long".to_string(),
        status: "input_needed".to_string(),
        current_state: Some("implement".to_string()),
        state_outputs: vec![ChoiceDefinition {
            label: "implemented".to_string(),
            requires_variables: Vec::new(),
            requires_artifacts: Vec::new(),
            description: Some("The work is done.".to_string()),
            requires_human_approval: false,
            resume_comment_field: None,
            exit: false,
            set: Default::default(),
        }],
        definition: Ok(definition.to_string()),
        request: Some(QueuedRequest::new(ConductorTrigger::Annotation, purpose)),
        pending_input: Some(json!({ "instruction": "Approve the parser." })),
        variables: json!({ "big": "z".repeat(100_000) }),
        events,
        last_agent_answer: Some("The parser is written.".to_string()),
        conversations,
        ..SnapshotInput::default()
    }
}

/// AE3: a gate summary is prompted with the core alone; every conversation
/// is a context file of its own, whole, and so is every event.
#[test]
fn a_gate_summary_keeps_conversations_and_events_out_of_the_prompt_and_uncut() {
    let input = long_task(ConductorPurpose::SummarizeGate);

    let snapshot = render(input.clone());

    assert!(!snapshot.core.contains("## Agent conversations"));
    assert!(!snapshot.core.contains("tool output"));
    assert!(!snapshot.core.contains("event 500"));
    assert!(!snapshot.core.contains("The parser is written."));
    assert!(snapshot
        .core
        .contains("- `implemented` — The work is done."));
    assert!(snapshot.core.contains("Approve the parser."));
    assert!(snapshot.core.contains("## Definition of the current state"));
    assert!(snapshot.core.contains("Write the parser."));
    assert!(
        !snapshot.core.contains("Review it."),
        "only the current state"
    );

    let file = |name: &str| {
        snapshot
            .files
            .iter()
            .find(|file| file.name == name)
            .unwrap_or_else(|| panic!("no {name}"))
            .content
            .read_to_string()
            .unwrap()
    };
    let conversations: Vec<_> = snapshot
        .files
        .iter()
        .filter(|file| file.name.starts_with("conversations/"))
        .collect();
    assert_eq!(conversations.len(), 4, "one file per attempt");
    assert_eq!(
        conversations[3].name,
        "conversations/004-implement-attempt-3.md"
    );
    assert_eq!(conversations[3].content, input.conversations[3].content);
    assert!(conversations[3].description.contains("current state"));
    assert!(file("events.md").contains(&format!("event 500 {}", "x".repeat(2_000))));
    assert!(file("workflow.yaml").contains("Review it."));
    assert!(file("variables.json").contains(&"z".repeat(100_000)));
}

/// The purposes that analyse the agent's answer find it in the core.
#[test]
fn an_output_choice_sees_the_agents_last_answer_in_the_prompt() {
    let snapshot = render(long_task(ConductorPurpose::ChooseOutput));
    assert!(snapshot
        .core
        .contains("## The agent's last answer in the current state"));
    assert!(snapshot.core.contains("The parser is written."));
}

/// A section with nothing in it has no file to list.
#[test]
fn an_execution_without_history_has_only_its_definition_as_a_context_file() {
    let snapshot = render(SnapshotInput {
        definition: Ok("name: empty\n".to_string()),
        ..SnapshotInput::default()
    });
    let names: Vec<_> = snapshot
        .files
        .iter()
        .map(|file| file.name.as_str())
        .collect();
    assert_eq!(names, ["workflow.yaml"]);
}

// ---------------------------------------------------------------------------
// The prompt
// ---------------------------------------------------------------------------

/// Compares `actual` with the snapshot file `name`, or rewrites the file
/// when `NARSOR_UPDATE_SNAPSHOTS` is set.
fn assert_snapshot(name: &str, actual: &str) {
    let path = fixtures().join("conductor").join(name);
    if std::env::var_os("NARSOR_UPDATE_SNAPSHOTS").is_some() {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, actual).unwrap();
        return;
    }
    let expected = fs::read_to_string(&path).unwrap_or_else(|error| {
        panic!(
            "read {}: {error} (run with NARSOR_UPDATE_SNAPSHOTS=1 to write it)",
            path.display()
        )
    });
    assert_eq!(
        actual, expected,
        "the prompt changed; if on purpose, rerun with NARSOR_UPDATE_SNAPSHOTS=1"
    );
}

#[test]
fn the_label_rescue_prompt_reads_as_recorded() {
    let prompt = conductor_prompt(
        ConductorPurpose::ChooseOutput,
        ConductorAccess::ReadOnlyWorkspace,
        "## Execution\n\n- execution: execution-1\n",
    );
    assert_snapshot("prompt_choose_output.txt", &prompt);
}

#[test]
fn the_diagnosis_prompt_reads_as_recorded() {
    let prompt = conductor_prompt(
        ConductorPurpose::DiagnoseFailure,
        ConductorAccess::Isolated,
        "## Execution\n\n- execution: execution-1\n",
    );
    assert_snapshot("prompt_diagnose_failure_isolated.txt", &prompt);
}

#[test]
fn every_purpose_offers_exactly_the_decisions_it_allows() {
    let purposes = [
        ConductorPurpose::ChooseOutput,
        ConductorPurpose::ChooseOutputAfterReprompt,
        ConductorPurpose::DiagnoseFailure,
        ConductorPurpose::ReplyToChat,
        ConductorPurpose::SummarizeGate,
        ConductorPurpose::DecideFork,
    ];
    let all = [
        DecisionKind::ChooseOutput,
        DecisionKind::Reprompt,
        DecisionKind::Escalate,
        DecisionKind::Retry,
        DecisionKind::Diagnose,
        DecisionKind::Reply,
        DecisionKind::Annotate,
    ];
    let mut offered = HashMap::new();
    for purpose in purposes {
        let prompt = conductor_prompt(purpose, ConductorAccess::Isolated, "");
        let contract = prompt
            .split("`decision` must be exactly one of:")
            .nth(1)
            .and_then(|rest| rest.split("`confidence` is").next())
            .unwrap();
        for kind in all {
            let listed = contract.contains(&format!("- `{}` —", kind.name()));
            assert_eq!(
                listed,
                narsor_engine::conductor::allowed_decisions(purpose).contains(&kind),
                "{} offered for {}",
                kind.name(),
                purpose.name()
            );
            offered.insert((purpose.name(), kind.name()), listed);
        }
    }
    assert!(!offered[&("diagnose_failure", "choose_output")]);
}

/// The task and the answer contract of `prompt`, split where the contract
/// lists the decisions.
fn task_and_contract(prompt: &str) -> (String, String) {
    let (task, contract) = prompt
        .split_once("`decision` must be exactly one of:")
        .expect("the answer contract");
    (task.to_string(), contract.to_string())
}

/// The modes of the autopilot differ in what the conductor is told, never in
/// what it may answer with.
#[test]
fn the_autopilot_modes_change_the_task_and_not_the_answer_contract() {
    let prompt_in = |mode| {
        conductor_prompt_for(
            ConductorPurpose::AnswerAgentQuestion,
            ConductorAccess::Isolated,
            "",
            &[],
            mode,
        )
    };
    let (task, contract) = task_and_contract(&prompt_in(Some(Autopilot::On)));
    let (best_effort_task, best_effort_contract) =
        task_and_contract(&prompt_in(Some(Autopilot::BestEffort)));

    assert_ne!(task, best_effort_task);
    assert_eq!(contract, best_effort_contract);
    assert_eq!(prompt_in(None), prompt_in(Some(Autopilot::On)));
}

#[tokio::test]
async fn a_chat_reply_stopped_on_the_usage_limit_fails_as_a_harness_failure() {
    let fixture = Fixture::new();
    let stream = fs::read_to_string(fixtures().join("claude-code/usage_limit_stop.ndjson"))
        .expect("read the usage-limit stream");
    fixture.claude.answers(&stream);

    let error = failed(
        fixture
            .invoker("claude-code")
            .invoke_once(&without_episode(
                &fixture,
                "chat-1",
                ConductorPurpose::ReplyToChat,
            ))
            .await,
    );

    assert!(
        error.starts_with("the conductor's harness 'claude-code' failed"),
        "{error}"
    );
}

// ---------------------------------------------------------------------------
// Chat mode (U7)
// ---------------------------------------------------------------------------

mod chat_mode_support {
    use super::*;
    use narsor_engine::conductor::chat_mode::{ChatModeSetup, ChatOperations, TurnGrant};
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// The operation endpoint of a runner, as far as the invoker sees it: a
    /// socket path and tokens that live until their grant is dropped.
    #[derive(Debug, Default)]
    pub struct FakeOperations {
        pub live: Arc<AtomicUsize>,
        pub issued: Arc<std::sync::Mutex<Vec<(String, String)>>>,
    }

    struct FakeGrant {
        token: String,
        live: Arc<AtomicUsize>,
    }

    impl TurnGrant for FakeGrant {
        fn token(&self) -> &str {
            &self.token
        }
    }

    impl Drop for FakeGrant {
        fn drop(&mut self) {
            self.live.fetch_sub(1, Ordering::SeqCst);
        }
    }

    impl ChatOperations for FakeOperations {
        fn socket(&self) -> Option<PathBuf> {
            Some(PathBuf::from("/run/narsor/operations.sock"))
        }

        fn begin_turn(&self, thread_id: &str) -> Box<dyn TurnGrant> {
            self.live.fetch_add(1, Ordering::SeqCst);
            let token = format!("turn-token-{}", self.issued.lock().unwrap().len() + 1);
            self.issued
                .lock()
                .unwrap()
                .push((thread_id.to_string(), token.clone()));
            Box::new(FakeGrant {
                token,
                live: Arc::clone(&self.live),
            })
        }
    }

    impl Fixture {
        /// The storage root the chat-mode paths hang under: the harness root.
        pub fn chat_setup(&self, operations: Arc<FakeOperations>) -> ChatModeSetup {
            let root = self.harness.root().join("storage");
            let mut setup = ChatModeSetup::new(
                &root,
                root.join("conductor-work"),
                "/opt/narsor/narsor-runner",
            );
            setup.internal_dirs = vec![root.join("narsor")];
            setup.operations = Some(operations);
            setup
        }

        /// An invoker on `harness` that runs chat replies as a chat.
        pub fn chat_invoker(
            &self,
            harness: &str,
            operations: Arc<FakeOperations>,
        ) -> HarnessInvoker {
            self.invoker(harness)
                .with_chat_mode(self.chat_setup(operations))
        }

        pub fn chat_registry(
            &self,
            harness: &str,
            operations: Arc<FakeOperations>,
        ) -> ConductorRegistry {
            ConductorRegistry::new(
                Arc::clone(&self.engine),
                Arc::new(self.chat_invoker(harness, operations)),
            )
        }
    }

    /// A Claude Code `result` line in `session` whose text is plain.
    pub fn claude_plain_reply(text: &str, session: &str) -> String {
        format!(
            "{}\n",
            json!({
                "type": "result",
                "subtype": "success",
                "is_error": false,
                "session_id": session,
                "result": text,
            })
        )
    }
}
use chat_mode_support::{claude_plain_reply, FakeOperations};

/// AE1: the second message of a thread with a live session sends exactly
/// the operator's text into the session.
#[tokio::test]
async fn a_later_chat_message_sends_only_the_operators_text_into_the_session() {
    let fixture = Fixture::new();
    fixture
        .claude
        .answers_on_call(1, &claude_plain_reply("First answer.", "session-1"))
        .answers_on_call(2, &claude_plain_reply("Second answer.", "session-1"));
    let registry = fixture.chat_registry("claude-code", Arc::new(FakeOperations::default()));
    let actor = registry.actor(&fixture.execution_id).expect("the actor");

    let first = actor
        .post_chat(MAIN_THREAD_ID, "what runs now?")
        .expect("post");
    reply_to(&fixture, &first).await;
    let second = actor
        .post_chat(MAIN_THREAD_ID, "and after it?")
        .expect("post");
    let reply = reply_to(&fixture, &second).await;

    assert_eq!(reply.kind, ChatEntryKind::Message);
    assert_eq!(reply.text, "Second answer.");
    let args = fixture.claude.args(2);
    assert_eq!(resumed_session(&args), Some("session-1"));
    assert_eq!(
        args.last().map(String::as_str),
        Some("and after it?"),
        "the operator's text is the whole prompt: {args:?}"
    );
    assert_eq!(fixture.claude.stdin(2), "");
    assert!(
        !fixture
            .invoker("claude-code")
            .context_dir(&fixture.execution_id)
            .exists(),
        "no context files are written in chat mode"
    );
    assert!(
        fixture
            .claude
            .args(1)
            .last()
            .unwrap()
            .contains("what runs now?"),
        "the first message carries the opening prompt"
    );
}

/// A chat invocation for the operator's `text`, in the main thread.
fn chat_invocation(fixture: &Fixture, text: &str, session: Option<&str>) -> Invocation {
    let message = ChatEntry::new(ChatAuthor::Operator, ChatEntryKind::Message, text);
    Invocation {
        invocation_id: "chat-1".to_string(),
        request: QueuedRequest::for_chat(&message),
        chat_message: Some(message),
        thread_session: session.map(str::to_string),
        ..fixture.rescue()
    }
}

/// The value after `flag`, up to the next flag.
fn values_of<'a>(args: &'a [String], flag: &str) -> Vec<&'a str> {
    args.iter()
        .skip_while(|arg| arg.as_str() != flag)
        .skip(1)
        .take_while(|arg| !arg.starts_with("--"))
        .map(String::as_str)
        .collect()
}

/// The one value that follows `flag`.
fn value_of<'a>(args: &'a [String], flag: &str) -> &'a str {
    let at = args
        .iter()
        .position(|arg| arg == flag)
        .unwrap_or_else(|| panic!("no {flag} in {args:?}"));
    &args[at + 1]
}

fn answer_text(outcome: InvocationOutcome) -> String {
    match outcome {
        InvocationOutcome::Answered(answer) => answer.message.expect("a message"),
        other => panic!("expected an answer, got {other:?}"),
    }
}

/// Every entry of the main thread, in order, as `(kind, text)`.
fn thread_of_entries(fixture: &Fixture) -> Vec<(ChatEntryKind, String)> {
    fixture
        .conductor_store()
        .read_chat_thread(MAIN_THREAD_ID, 0)
        .expect("read the thread")
        .into_iter()
        .map(|entry| (entry.kind, entry.text))
        .collect()
}

#[test]
fn the_opening_prompt_reads_as_recorded() {
    use narsor_engine::conductor::chat_mode::{opening_prompt, OpeningInput};
    use narsor_engine::conductor::prompt::ConductorRepository;

    let readable = [
        PathBuf::from("/storage/state/executions/exec-1"),
        PathBuf::from("/storage/materials"),
        PathBuf::from("/storage/outbox"),
    ];
    let repositories = [
        ConductorRepository {
            name: "api".to_string(),
            path: "/storage/workspace/api".to_string(),
            description: Some("REST backend\n of the shop".to_string()),
        },
        ConductorRepository {
            name: "docs".to_string(),
            path: "/storage/workspace/docs".to_string(),
            description: None,
        },
    ];
    let state = r#"{"version":1,"pass_active":true,"harness":"claude-code"}"#;

    let prompt = opening_prompt(&OpeningInput {
        readable: &readable,
        own_dir: Path::new("/storage/conductor-work"),
        chat_file: Path::new("/storage/state/executions/exec-1/conductor/chat.jsonl"),
        earlier_thread: None,
        runner_state: Some(state),
        repositories: &repositories,
        has_tools: true,
        message: "Use the large tier for review.",
    });

    assert_snapshot("chat_opening_prompt.txt", &prompt);
    // R8: the picture of the task is the files', not a copy of a step.
    for step_detail in [
        "# Snapshot of the execution",
        "Current state",
        "last answer",
    ] {
        assert!(!prompt.contains(step_detail), "{step_detail}");
    }
    // R19, AE5: what only the operator does, and where.
    for action in ["a transition", "answer the input", "restart", "abort"] {
        assert!(prompt.contains(action), "{action}");
    }
    assert!(prompt.contains("do not try it"));
    assert!(prompt.contains("REST backend of the shop"));
    assert!(prompt.ends_with("Use the large tier for review."));
}

/// The first message opens a session: the opening prompt, a chat-mode
/// permission set, and the operations server with the token of the turn.
#[tokio::test]
async fn the_first_message_opens_a_session_with_the_opening_prompt_and_chat_permissions() {
    let fixture = Fixture::new_multi_repository();
    fixture
        .claude
        .answers(&claude_plain_reply("Hello, operator.", "session-1"));
    fs::write(
        fixture
            .harness
            .store()
            .paths()
            .runner_state_file(&fixture.execution_id),
        r#"{"version":1,"harness":"claude-code","pass_active":false}"#,
    )
    .expect("write the runner state");
    let operations = Arc::new(FakeOperations::default());
    let setup = fixture.chat_setup(Arc::clone(&operations));
    let invoker = fixture.chat_invoker("claude-code", Arc::clone(&operations));

    let outcome = invoker
        .invoke_once(&chat_invocation(&fixture, "what runs now?", None))
        .await;

    assert_eq!(answer_text(outcome), "Hello, operator.");
    let args = fixture.claude.args(1);
    assert!(!args.contains(&"--json-schema".to_string()), "{args:?}");
    assert_eq!(value_of(&args, "--permission-mode"), "acceptEdits");
    assert_eq!(
        fixture.claude.cwd(1).canonicalize().unwrap(),
        setup.own_dir.canonicalize().unwrap(),
        "the conductor works in its own directory"
    );
    // The readable part and the repositories are added; the internal part
    // and the private home never are.
    let added = values_of(&args, "--add-dir");
    let paths = fixture.harness.store().paths().clone();
    let readable = paths.readable_paths(&setup.storage_root, &fixture.execution_id);
    for dir in readable.iter().cloned().chain([
        fixture.harness.workspace_dir().join("code"),
        fixture.harness.workspace_dir().join("docs"),
    ]) {
        assert!(
            added.contains(&dir.to_str().unwrap()),
            "{dir:?} in {added:?}"
        );
    }
    for hidden in [&setup.home_dir, &setup.internal_dirs[0]] {
        assert!(
            added.iter().all(|dir| !Path::new(dir).starts_with(hidden)),
            "{hidden:?} in {added:?}"
        );
    }
    let denied = values_of(&args, "--disallowedTools");
    let execution_dir = readable[0].to_str().unwrap().trim_start_matches('/');
    for rule in [
        format!("Edit(//{execution_dir}/**)"),
        format!("Write(//{execution_dir}/**)"),
        format!(
            "Edit(//{}/**)",
            fixture
                .harness
                .workspace_dir()
                .join("code")
                .to_str()
                .unwrap()
                .trim_start_matches('/')
        ),
        format!(
            "Read(//{}/**)",
            setup.internal_dirs[0]
                .to_str()
                .unwrap()
                .trim_start_matches('/')
        ),
        format!(
            "Read(//{}/**)",
            setup.home_dir.to_str().unwrap().trim_start_matches('/')
        ),
    ] {
        assert!(denied.contains(&rule.as_str()), "{rule} in {denied:?}");
    }
    let allowed = values_of(&args, "--allowedTools");
    assert!(allowed.contains(&"mcp__narsor__*") && allowed.contains(&"Bash(git:*)"));
    assert!(
        !allowed.contains(&"Edit") && !allowed.contains(&"Write"),
        "writes are allowed for the conductor's own directory only: {allowed:?}"
    );
    assert!(args.contains(&"--strict-mcp-config".to_string()));
    // The config is a private file that held the token while the harness ran,
    // is gone now, and never showed in argv.
    let config_path = PathBuf::from(value_of(&args, "--mcp-config"));
    assert!(!config_path.exists(), "the config file is removed");
    assert!(config_path.starts_with(paths.internal_root()));
    assert!(args.iter().all(|arg| !arg.contains("turn-token-1")));
    let config: Value =
        serde_json::from_str(&fixture.claude.mcp_config(1)).expect("MCP config is JSON");
    assert_eq!(fixture.claude.mcp_config_modes(1), "600\n700");
    let server = &config["mcpServers"]["narsor"];
    assert_eq!(server["command"], "/opt/narsor/narsor-runner");
    assert_eq!(server["args"], json!(["conductor-tools"]));
    assert_eq!(server["env"]["NARSOR_CONDUCTOR_TOKEN"], "turn-token-1");
    assert_eq!(
        server["env"]["NARSOR_CONDUCTOR_SOCKET"],
        "/run/narsor/operations.sock"
    );

    // The turn's token is revoked, and it never reaches the prompt.
    assert_eq!(operations.live.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(
        *operations.issued.lock().unwrap(),
        [(MAIN_THREAD_ID.to_string(), "turn-token-1".to_string())]
    );
    let prompt = args.last().unwrap();
    assert!(prompt.ends_with("what runs now?"), "{prompt}");
    assert!(prompt.contains("pass_active"), "the runner state is in it");
    assert!(prompt.contains(&format!("{}/conductor/chat.jsonl", readable[0].display())));
    assert!(!prompt.contains("turn-token-1"));
}

/// AE2 (R3): a session the harness cannot resume is replaced by a new one,
/// told by a notice that comes before the answer.
#[tokio::test]
async fn a_refused_session_starts_a_new_one_with_a_notice_before_the_answer() {
    let fixture = Fixture::new();
    fixture
        .claude
        .answers_on_call(1, &claude_plain_reply("First answer.", "session-1"))
        .fails_on_call(2, 1, "No conversation found with session ID: session-1")
        .answers_on_call(3, &claude_plain_reply("Fresh answer.", "session-2"));
    let registry = fixture.chat_registry("claude-code", Arc::new(FakeOperations::default()));
    let actor = registry.actor(&fixture.execution_id).expect("the actor");

    let first = actor.post_chat(MAIN_THREAD_ID, "one").expect("post");
    reply_to(&fixture, &first).await;
    let second = actor.post_chat(MAIN_THREAD_ID, "two").expect("post");
    let reply = reply_to(&fixture, &second).await;

    assert_eq!(reply.text, "Fresh answer.");
    assert_eq!(resumed_session(&fixture.claude.args(2)), Some("session-1"));
    let fresh = fixture.claude.args(3);
    assert_eq!(resumed_session(&fresh), None);
    let prompt = fresh.last().unwrap();
    let chat_file = fixture
        .harness
        .store()
        .paths()
        .conductor_dir(&fixture.execution_id)
        .join("chat.jsonl");
    assert!(prompt.contains(chat_file.to_str().unwrap()), "{prompt}");
    assert!(prompt.contains("has earlier messages"), "{prompt}");
    assert!(prompt.ends_with("two"));
    let kinds: Vec<_> = thread_of_entries(&fixture)
        .into_iter()
        .map(|(kind, _)| kind)
        .collect();
    assert_eq!(
        kinds,
        [
            ChatEntryKind::Message,
            ChatEntryKind::Message,
            ChatEntryKind::Message,
            ChatEntryKind::Notice,
            ChatEntryKind::Message,
        ],
        "the notice stands right before the answer"
    );
    assert_eq!(
        session_of(&fixture, MAIN_THREAD_ID).as_deref(),
        Some("session-2")
    );
}

/// Codex has no verified resume for chat: its first message runs in the
/// sandbox of its own directory, and every later message opens a new session
/// with a notice.
#[tokio::test]
async fn codex_runs_in_a_workspace_write_sandbox_and_opens_a_new_session_each_message() {
    let fixture = Fixture::new();
    fixture.codex.answers(&codex_answer("Codex answer."));
    let operations = Arc::new(FakeOperations::default());
    let setup = fixture.chat_setup(Arc::clone(&operations));
    let registry = fixture.chat_registry("codex", operations);
    let actor = registry.actor(&fixture.execution_id).expect("the actor");

    let first = actor.post_chat(MAIN_THREAD_ID, "one").expect("post");
    reply_to(&fixture, &first).await;
    let second = actor.post_chat(MAIN_THREAD_ID, "two").expect("post");
    reply_to(&fixture, &second).await;

    let args = fixture.codex.args(1);
    assert_eq!(value_of(&args, "--sandbox"), "workspace-write");
    assert_eq!(
        fixture.codex.cwd(1).canonicalize().unwrap(),
        setup.own_dir.canonicalize().unwrap()
    );
    let options = args.join(" ");
    assert!(
        options.contains("mcp_servers.narsor.command=\"/opt/narsor/narsor-runner\""),
        "{options}"
    );
    assert!(options.contains("mcp_servers.narsor.args=[\"conductor-tools\"]"));
    assert!(options.contains("\"NARSOR_CONDUCTOR_TOKEN\"=\"turn-token-1\""));
    assert!(!args.contains(&"resume".to_string()));
    assert!(
        !args.contains(&"resume".to_string())
            && !fixture.codex.args(2).contains(&"resume".to_string()),
        "no resume"
    );
    assert!(fixture.codex.args(2).last().unwrap().ends_with("two"));
    let notices = thread_of_entries(&fixture)
        .into_iter()
        .filter(|(kind, _)| *kind == ChatEntryKind::Notice)
        .count();
    assert_eq!(notices, 1, "only the second message lost a conversation");
}

/// A harness without a chat mode gets a notice, and nothing runs.
#[tokio::test]
async fn a_harness_without_chat_mode_gets_a_notice_and_no_run() {
    let fixture = Fixture::new();
    let registry = fixture.chat_registry("opencode", Arc::new(FakeOperations::default()));
    let actor = registry.actor(&fixture.execution_id).expect("the actor");

    let message = actor.post_chat(MAIN_THREAD_ID, "hello").expect("post");
    let reply = reply_to(&fixture, &message).await;

    assert_eq!(reply.kind, ChatEntryKind::Notice);
    assert!(
        reply.text.contains("claude-code or the codex"),
        "{}",
        reply.text
    );
    assert_eq!(fixture.opencode.calls(), 0);
    assert!(fixture
        .conductor_store()
        .unanswered_chat()
        .unwrap()
        .is_empty());
}

/// The answer is untrusted text: terminal escape sequences do not reach the
/// chat.
#[tokio::test]
async fn escape_sequences_in_an_answer_are_not_stored() {
    let fixture = Fixture::new();
    fixture.claude.answers(&claude_plain_reply(
        "\u{1b}[2J\u{1b}]0;owned\u{7}All good.\r\nSecond line.",
        "session-1",
    ));
    let invoker = fixture.chat_invoker("claude-code", Arc::new(FakeOperations::default()));

    let text = answer_text(
        invoker
            .invoke_once(&chat_invocation(&fixture, "status?", None))
            .await,
    );

    assert!(
        text.chars().all(|c| c == '\n' || !c.is_control()),
        "{text:?}"
    );
    assert!(text.contains("All good.\nSecond line."), "{text:?}");
}

/// A stop on the usage limit is an error entry, and the thread keeps the
/// session the harness opened: the next message resumes it.
#[tokio::test]
async fn a_usage_limit_stop_is_an_error_entry_and_the_next_message_resumes_the_session() {
    let fixture = Fixture::new();
    let stream = fs::read_to_string(fixtures().join("claude-code/usage_limit_stop.ndjson"))
        .expect("read the usage-limit stream");
    fixture.claude.answers_on_call(1, &stream).answers_on_call(
        2,
        &claude_plain_reply("Back again.", "00000000-0000-4000-8000-000000000301"),
    );
    let registry = fixture.chat_registry("claude-code", Arc::new(FakeOperations::default()));
    let actor = registry.actor(&fixture.execution_id).expect("the actor");

    let first = actor.post_chat(MAIN_THREAD_ID, "one").expect("post");
    let stopped = reply_to(&fixture, &first).await;
    actor.state();
    let second = actor.post_chat(MAIN_THREAD_ID, "two").expect("post");
    let reply = reply_to(&fixture, &second).await;

    assert_eq!(stopped.kind, ChatEntryKind::Error);
    assert!(stopped.text.contains("usage limit"), "{}", stopped.text);
    assert_eq!(fixture.claude.calls(), 2, "the stop is not run again");
    assert_eq!(
        resumed_session(&fixture.claude.args(2)),
        Some("00000000-0000-4000-8000-000000000301")
    );
    assert_eq!(reply.text, "Back again.");
}

/// R25: the automatic purposes keep today's prompt, schema and JSON
/// parsing, whether or not the invoker has chat mode.
#[tokio::test]
async fn automatic_purposes_keep_their_prompt_and_json_contract_in_a_chat_mode_invoker() {
    let plain = Fixture::new();
    plain.claude.answers(&claude_answer(CHOOSE_DONE));
    plain
        .invoker("claude-code")
        .invoke_once(&plain.rescue())
        .await;

    let chat = Fixture::new();
    chat.claude.answers(&claude_answer(CHOOSE_DONE));
    let outcome = chat
        .chat_invoker("claude-code", Arc::new(FakeOperations::default()))
        .invoke_once(&chat.rescue())
        .await;

    let response = answered(outcome, ConductorPurpose::ChooseOutput);
    assert!(matches!(response.decision, Decision::ChooseOutput { .. }));
    let (plain_args, chat_args) = (plain.claude.args(1), chat.claude.args(1));
    assert!(chat_args.contains(&"--json-schema".to_string()));
    assert_eq!(value_of(&chat_args, "--permission-mode"), "plan");
    assert!(!chat_args.contains(&"--mcp-config".to_string()));
    assert_eq!(
        plain_args.last().map(|prompt| prompt.lines().next()),
        chat_args.last().map(|prompt| prompt.lines().next()),
    );
}

/// The workspace check: a turn that moves a repository's `HEAD` while no
/// pass runs leaves a notice; a turn that changes nothing, or during which a
/// pass ran, leaves none.
#[tokio::test]
async fn a_turn_that_changes_a_workspace_repository_without_a_pass_gets_a_notice() {
    fn git(dir: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .status()
            .expect("run git");
        assert!(status.success(), "git {args:?}");
    }
    let fixture = Fixture::new();
    let repository = fixture.harness.workspace_dir();
    git(&repository, &["init", "-q"]);
    git(
        &repository,
        &["commit", "-q", "--allow-empty", "-m", "start"],
    );
    // The harness of the second turn commits in the repository first.
    let wrapper = fixture.claude.dir.join("committing_harness.sh");
    fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nif [ -f '{marker}' ]; then git -C '{repo}' -c user.name=t -c user.email=t@example.com commit -q --allow-empty -m conductor; fi\nexec '{fake}' \"$@\"\n",
            marker = fixture.claude.dir.join("commit").display(),
            repo = repository.display(),
            fake = fixture.claude.program().as_str(),
        ),
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    }
    fixture
        .claude
        .answers(&claude_plain_reply("Done.", "session-1"));
    let registry_with = |wrapper: &Path| {
        let harnesses = HarnessRegistry::defaults().with_adapter(Arc::new(
            ClaudeCodeAdapter::with_program(wrapper.to_string_lossy().into_owned()),
        ));
        let invoker = HarnessInvoker::new(
            fixture.harness.store(),
            fixture.harness.root().join("catalog"),
            fixture.work_dir(),
        )
        .with_harnesses(harnesses)
        .with_default_harness_source(Arc::new("claude-code".to_string()))
        .with_chat_mode(fixture.chat_setup(Arc::new(FakeOperations::default())));
        ConductorRegistry::new(Arc::clone(&fixture.engine), Arc::new(invoker))
    };
    let registry = registry_with(&wrapper);
    let actor = registry.actor(&fixture.execution_id).expect("the actor");

    // A quiet turn.
    let first = actor.post_chat(MAIN_THREAD_ID, "one").expect("post");
    reply_to(&fixture, &first).await;
    actor.state();
    assert!(
        thread_of_entries(&fixture)
            .iter()
            .all(|(kind, _)| *kind != ChatEntryKind::Notice),
        "nothing changed"
    );

    // A turn in which the conductor's process commits.
    fs::write(fixture.claude.dir.join("commit"), "").unwrap();
    let second = actor.post_chat(MAIN_THREAD_ID, "two").expect("post");
    reply_to(&fixture, &second).await;
    actor.state();
    let entries = thread_of_entries(&fixture);
    let notice = entries
        .iter()
        .position(|(kind, text)| {
            *kind == ChatEntryKind::Notice && text.contains("Workspace changed")
        })
        .unwrap_or_else(|| panic!("no workspace notice in {entries:?}"));
    assert_eq!(
        entries[notice + 1].0,
        ChatEntryKind::Message,
        "before the answer"
    );

    // The same change while a pass ran: no notice, the check is skipped.
    fixture.claude.sleeps(1);
    let third = actor.post_chat(MAIN_THREAD_ID, "three").expect("post");
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while fixture.claude.calls() < 3 {
        assert!(
            std::time::Instant::now() < deadline,
            "the harness never ran"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    fixture
        .engine
        .record_event(
            &fixture.execution_id,
            EventData::StateEntered {
                state_id: "step_one".to_string(),
            },
        )
        .expect("record an event of a pass");
    reply_to(&fixture, &third).await;
    actor.state();
    let notices = thread_of_entries(&fixture)
        .iter()
        .filter(|(kind, _)| *kind == ChatEntryKind::Notice)
        .count();
    assert_eq!(notices, 1, "the third turn gave no new notice");
}
