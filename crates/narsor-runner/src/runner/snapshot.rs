//! Turning the Engine's files into a [`RunnerSnapshot`] (KTD3, KTD4).
//!
//! Positions and summaries only: the event cursor, the step timeline, the
//! request the Engine waits on and per-attempt conversation *counts*. Raw
//! conversation lines, workspace files and secret values never enter a
//! snapshot; the owner reads a transcript page by page through the relay
//! (the control loop answers `conversation_pages` poll requests), and nothing of
//! it is kept centrally.
//!
//! Everything is read back from task storage rather than from memory, so a
//! snapshot after a restart says exactly what one before it would have —
//! the event cursor in particular comes from the log, which outlives every
//! incarnation and therefore never goes backwards.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};

use crate::conductor::{pending_chat_proposals, ConductorStore};
use crate::domain::runner_snapshot::{PendingInputRef, RunnerSnapshot};
use crate::domain::{ExecutionStatus, ParamType, WorkflowDefinition, WorkflowExecution};
use crate::engine::conversation_summary::summaries;
pub(crate) use crate::engine::conversation_summary::ConversationCache;
use crate::engine::{
    current_timeline, resumable_agent_session, step_failure, usage_wait, Engine, InputContinuation,
    PendingHumanInput,
};
use crate::persistence::ExecutionStore;
use narsor_protocol::controller::{
    AttentionItem, AttentionKind, ConversationAvailability, ExecutionCursor, HarnessUnavailable,
    RunnerProblem, UsageLimitWait,
};

use super::workspaces::WorkspaceTracker;
use super::RunnerError;

/// What the runner knows beyond the files.
pub(crate) struct SnapshotContext<'a> {
    /// The headers of the task's workspaces.
    pub workspaces: &'a WorkspaceTracker,
    /// The execution on this storage, once it exists.
    pub execution_id: Option<&'a str>,
    /// Whether an Engine pass is driving it right now.
    pub pass_active: bool,
    /// Why the runner cannot work, when it cannot.
    pub problem: Option<RunnerProblem>,
    /// Whether the runner is stopping at a safe point it has already
    /// recorded on storage. Only then does a snapshot claim `safe_point`:
    /// the control plane lets compute be removed the moment it accepts one
    /// during a pause (KTD2), so the claim must never run ahead of the
    /// runner's own durable record of stopping.
    pub stopping: bool,
    /// Why the runner hosts no conductor; `None` while it hosts one.
    pub conductor_unavailable: Option<&'a str>,
    /// The default harness the task cannot switch to, while it cannot.
    pub default_harness_unavailable: Option<&'a HarnessUnavailable>,
}

/// Builds the snapshot of the storage's execution, without a sequence (the
/// caller stamps it).
pub(crate) fn build(
    engine: &Engine,
    cache: &mut ConversationCache,
    context: SnapshotContext<'_>,
) -> Result<RunnerSnapshot, RunnerError> {
    let Some(execution_id) = context.execution_id else {
        let observed_at = Utc::now();
        return Ok(RunnerSnapshot {
            snapshot_sequence: 0,
            // Nothing exists to have a status yet; `Unknown` is the honest
            // answer, and the problem (if any) says why.
            execution_status: ExecutionStatus::Unknown,
            execution_cursor: ExecutionCursor::default(),
            event_cursor: 0,
            pending_input: None,
            gate_watch: None,
            conversation: ConversationAvailability::default(),
            timeline: None,
            safe_point: context.stopping && !context.pass_active,
            attention: attention_items(None, context.problem.as_ref(), observed_at),
            problem: context.problem,
            conductor_available: context.conductor_unavailable.is_none(),
            agent_session_resumable: false,
            conductor_unavailable_reason: context.conductor_unavailable.map(str::to_string),
            default_harness_unavailable: context.default_harness_unavailable.cloned(),
            workspaces: context.workspaces.headers(&BTreeMap::new()),
            generated_title: engine.generated_title(),
            usage_wait: None,
            observed_at,
        });
    };

    let store = engine.store();
    let execution = store.load_execution(execution_id)?;
    let events = store.event_log(execution_id).read_all()?;
    let event_cursor = events.last().map_or(0, |event| event.sequence);
    let conversations = store.conversation_store(execution_id);
    let recorded = conversations.recorded_attempt_ids()?;
    let timeline = current_timeline(store, execution_id, &events, execution.status, &recorded);

    adopt_stored_title(engine, execution_id);
    let observed_at = Utc::now();
    let pending = engine.pending_input(execution_id)?;
    let mut attention = attention_items(pending.as_ref(), context.problem.as_ref(), observed_at);
    attention.extend(conductor_attention(
        store,
        &execution,
        context.conductor_unavailable.is_none(),
    )?);
    attention.sort_by_key(|item| item.since);
    // Reported beside the request it belongs to: the request's id is the
    // gate's episode.
    let gate_watch = pending
        .as_ref()
        .and_then(|pending| pending.request.gate_watch.clone());
    let pending_input = pending.map(|pending| PendingInputRef {
        id: pending.episode_key().to_string(),
        attempt_id: (pending.continuation == InputContinuation::ResumeAgent)
            .then(|| pending.action_execution_id().to_string()),
        form: pending,
    });

    let conversation = if !context.stopping {
        ConversationAvailability::Live {
            attempts: summaries(&conversations, &recorded, &timeline, cache)?.attempts,
        }
    } else {
        ConversationAvailability::Unavailable {
            reason: "the runner is stopping".to_string(),
        }
    };

    let current_position = timeline
        .positions
        .iter()
        .rev()
        .find(|position| position.action_execution_id.is_some());
    let current_step_position = current_position
        .filter(|position| Some(position.state_id.as_str()) == execution.current_state.as_deref());

    Ok(RunnerSnapshot {
        snapshot_sequence: 0,
        execution_status: execution.status,
        execution_cursor: ExecutionCursor {
            execution_id: Some(execution.id.clone()),
            current_state: execution.current_state.clone(),
            action_execution_id: current_position
                .and_then(|position| position.action_execution_id.clone()),
            current_action_type: current_step_position
                .and_then(|position| position.action_type.clone()),
            current_decision_by: current_step_position
                .and_then(|position| position.decision_by.clone()),
        },
        event_cursor,
        pending_input,
        gate_watch,
        conversation,
        timeline: Some(timeline),
        safe_point: context.stopping && !context.pass_active,
        attention,
        problem: context.problem,
        conductor_available: context.conductor_unavailable.is_none(),
        agent_session_resumable: resumable_agent_session(store, &execution, &events).is_some(),
        conductor_unavailable_reason: context.conductor_unavailable.map(str::to_string),
        default_harness_unavailable: context.default_harness_unavailable.cloned(),
        workspaces: context.workspaces.headers(&execution.context.workspace_prs),
        generated_title: engine.generated_title(),
        usage_wait: reported_usage_wait(&execution),
        observed_at,
    })
}

/// The wait for the harness's usage limit, while the execution is parked on
/// it. Read from the execution's record, so a runner started after the stop
/// reports it too. The record outlives a cancel, so only a paused execution
/// waits.
fn reported_usage_wait(execution: &WorkflowExecution) -> Option<UsageLimitWait> {
    if execution.status != ExecutionStatus::Paused {
        return None;
    }
    match usage_wait(execution) {
        Ok(wait) => wait.map(|wait| UsageLimitWait {
            harness: wait.harness,
            resets_at: wait.resets_at,
        }),
        Err(error) => {
            tracing::warn!(%error, "the usage-limit wait of the execution cannot be read");
            None
        }
    }
}

/// What waits on the owner, oldest first: the request the engine holds
/// (classified by what answering it does) and the runner's own problem.
///
/// Metadata only. A problem has no age of its own — it is reported again
/// by every snapshot of the same incarnation — so it counts from the
/// snapshot that says it.
pub(crate) fn attention_items(
    pending: Option<&PendingHumanInput>,
    problem: Option<&RunnerProblem>,
    observed_at: DateTime<Utc>,
) -> Vec<AttentionItem> {
    let mut items: Vec<AttentionItem> = pending
        .map(|pending| AttentionItem {
            kind: match pending.continuation {
                InputContinuation::CompleteStep | InputContinuation::ResumeAgent => {
                    AttentionKind::Question
                }
                InputContinuation::ResolveOutput => AttentionKind::Problem,
                InputContinuation::ApproveOutput => AttentionKind::Approval,
                InputContinuation::ResolvePermission => AttentionKind::Problem,
                InputContinuation::EntryLimit => AttentionKind::EntryLimit,
            },
            state_id: Some(pending.state_id.to_string()),
            since: pending.requested_at,
            waiting_id: pending.episode_key().to_string(),
        })
        .into_iter()
        .collect();
    items.extend(problem.map(|problem| AttentionItem {
        kind: AttentionKind::Problem,
        state_id: None,
        since: observed_at,
        waiting_id: problem.code.clone(),
    }));
    items.sort_by_key(|item| item.since);
    items
}

/// What waits on the owner because of a step that failed or a proposal of
/// the conductor's (U5).
///
/// A failed step is waiting whether or not a conductor looks at it: with
/// one the owner finds its diagnosis and proposals in the conductor's
/// state, without one the bare failure. Its identity is the failure's key,
/// the one a restart of the step names. A proposal from the chat counts
/// only while a conductor runs to carry it out.
fn conductor_attention(
    store: &ExecutionStore,
    execution: &WorkflowExecution,
    conductor_available: bool,
) -> Result<Vec<AttentionItem>, RunnerError> {
    let mut items = Vec::new();
    if execution.status == ExecutionStatus::Failed {
        if let Ok(Some(failure)) = step_failure(execution) {
            items.push(AttentionItem {
                kind: AttentionKind::FailedStep,
                state_id: Some(failure.state_id.to_string()),
                since: execution.completed_at.unwrap_or(execution.started_at),
                waiting_id: failure.key().to_string(),
            });
        }
    }
    if conductor_available {
        for proposal in pending_chat_proposals(store, &execution.id)? {
            items.push(AttentionItem {
                kind: AttentionKind::ConductorProposal,
                state_id: proposal.record.state_id.clone(),
                since: proposal.at,
                waiting_id: proposal.proposal_id,
            });
        }
    }
    Ok(items)
}

/// Takes the title the conductor stored into the engine, once it exists, so
/// the steps rendered from then on and this snapshot carry it.
fn adopt_stored_title(engine: &Engine, execution_id: &str) {
    if engine.generated_title().is_some() {
        return;
    }
    let store = ConductorStore::new(engine.store().paths(), execution_id);
    match store.load_generated_title() {
        Ok(Some(title)) => engine.set_generated_title(Some(title)),
        Ok(None) => {}
        Err(error) => tracing::warn!(%error, "the generated title cannot be read"),
    }
}

/// The longest description the conductor is given, in characters.
const DESCRIPTION_MAX_CHARS: usize = 2000;

/// The text the conductor names the task from: the text inputs (`string` and
/// `text`) in the order they are declared. Empty when the task has no text
/// at all.
pub(crate) fn task_description(
    definition: &WorkflowDefinition,
    execution: &WorkflowExecution,
) -> String {
    let text = definition
        .inputs
        .iter()
        .filter(|input| matches!(input.param_type, ParamType::String | ParamType::Text))
        .filter_map(|input| execution.inputs.get(&input.name)?.as_str())
        .filter(|text| !text.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    text.trim().chars().take(DESCRIPTION_MAX_CHARS).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::domain::{Context, EventData, Workspace};
    use crate::engine::conversation_summary::read_summaries;

    struct TempRoot(std::path::PathBuf);

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn execution(id: &str) -> WorkflowExecution {
        WorkflowExecution {
            id: id.to_string(),
            workflow_id: "summaries".to_string(),
            workflow_version: 1,
            status: ExecutionStatus::Running,
            current_state: Some("plan".to_string()),
            started_at: Utc::now(),
            completed_at: None,
            inputs: serde_json::json!({}),
            context: Context::new(),
            workspace: Workspace::local_folder("/tmp/none".to_string()),
            current_action_execution: None,
            metadata: serde_json::json!({}),
        }
    }

    fn started(attempt: &str) -> EventData {
        EventData::ActionStarted {
            action_execution_id: attempt.to_string(),
            state_id: "plan".to_string(),
            action_type: "agent".to_string(),
            decision_by: None,
        }
    }

    #[test]
    fn the_cursor_carries_the_kind_of_the_current_step() {
        let root =
            TempRoot(std::env::temp_dir().join(format!("narsor-cursor-{}", uuid::Uuid::new_v4())));
        let store = ExecutionStore::new(&root.0);
        let execution = execution("exec-1");
        store.save_execution(&execution).expect("execution");
        store
            .event_log("exec-1")
            .append_next(
                &execution.id,
                EventData::ActionStarted {
                    action_execution_id: "act-1".to_string(),
                    state_id: "plan".to_string(),
                    action_type: "decision".to_string(),
                    decision_by: Some("human".to_string()),
                },
            )
            .expect("event");

        let engine = Engine::new(store.clone());
        let workspaces = WorkspaceTracker::new(
            &crate::runner::storage::TaskStorage::new(&root.0),
            &crate::domain::TaskWorkspace::none(),
            std::sync::Arc::new(tokio::sync::Notify::new()),
        );
        let snapshot = build(
            &engine,
            &mut ConversationCache::default(),
            SnapshotContext {
                workspaces: &workspaces,
                execution_id: Some("exec-1"),
                pass_active: false,
                problem: None,
                stopping: false,
                conductor_unavailable: Some("no conductor in this test"),
                default_harness_unavailable: None,
            },
        )
        .expect("snapshot");

        let cursor = snapshot.execution_cursor;
        assert_eq!(cursor.action_execution_id.as_deref(), Some("act-1"));
        assert_eq!(cursor.current_action_type.as_deref(), Some("decision"));
        assert_eq!(cursor.current_decision_by.as_deref(), Some("human"));
    }

    #[test]
    fn the_cursor_has_no_kind_when_the_current_step_has_not_started() {
        let root =
            TempRoot(std::env::temp_dir().join(format!("narsor-cursor-{}", uuid::Uuid::new_v4())));
        let store = ExecutionStore::new(&root.0);
        let mut execution = execution("exec-2");
        execution.current_state = Some("review".to_string());
        store.save_execution(&execution).expect("execution");
        store
            .event_log("exec-2")
            .append_next(
                &execution.id,
                EventData::ActionStarted {
                    action_execution_id: "act-plan".to_string(),
                    state_id: "plan".to_string(),
                    action_type: "decision".to_string(),
                    decision_by: Some("human".to_string()),
                },
            )
            .expect("event");

        let engine = Engine::new(store.clone());
        let workspaces = WorkspaceTracker::new(
            &crate::runner::storage::TaskStorage::new(&root.0),
            &crate::domain::TaskWorkspace::none(),
            std::sync::Arc::new(tokio::sync::Notify::new()),
        );
        let snapshot = build(
            &engine,
            &mut ConversationCache::default(),
            SnapshotContext {
                workspaces: &workspaces,
                execution_id: Some("exec-2"),
                pass_active: false,
                problem: None,
                stopping: false,
                conductor_unavailable: Some("no conductor in this test"),
                default_harness_unavailable: None,
            },
        )
        .expect("snapshot");

        let cursor = snapshot.execution_cursor;
        assert_eq!(cursor.action_execution_id.as_deref(), Some("act-plan"));
        assert_eq!(cursor.current_action_type, None);
        assert_eq!(cursor.current_decision_by, None);
    }

    /// The snapshot says whether the owner's message would continue the
    /// current step's session: one its harness reported while the step ran,
    /// or the one the failure of the step records; not when there is none.
    #[test]
    fn the_snapshot_says_whether_the_steps_session_can_be_continued() {
        use crate::engine::timeline_file::{record_session, ReportedSession};

        let cases = [
            (
                "a session reported mid-step",
                ExecutionStatus::Running,
                true,
                None,
            ),
            ("no session", ExecutionStatus::Running, false, None),
            (
                "a failure in a session",
                ExecutionStatus::Failed,
                false,
                Some("s-failed"),
            ),
        ];
        for (name, status, reported, failed_in) in cases {
            let root = TempRoot(
                std::env::temp_dir().join(format!("narsor-resumable-{}", uuid::Uuid::new_v4())),
            );
            let store = ExecutionStore::new(&root.0);
            let mut execution = execution("exec-r");
            execution.status = status;
            if let Some(session) = failed_in {
                execution.metadata = serde_json::json!({ "engine": { "step_failure": {
                    "state_id": "plan",
                    "action_execution_id": "act-1",
                    "episode": "act-1",
                    "error": "the build broke",
                    "side_effect_free": false,
                    "harness": "claude-code",
                    "harness_session_id": session,
                } } });
            }
            store.save_execution(&execution).expect("execution");
            store
                .event_log("exec-r")
                .append_next(&execution.id, started("act-1"))
                .expect("event");
            if reported {
                record_session(
                    &store,
                    "exec-r",
                    "act-1",
                    ReportedSession {
                        harness: "claude-code".to_string(),
                        harness_session_id: "s-1".to_string(),
                    },
                )
                .expect("session");
            }

            let engine = Engine::new(store.clone());
            let workspaces = WorkspaceTracker::new(
                &crate::runner::storage::TaskStorage::new(&root.0),
                &crate::domain::TaskWorkspace::none(),
                std::sync::Arc::new(tokio::sync::Notify::new()),
            );
            let snapshot = build(
                &engine,
                &mut ConversationCache::default(),
                SnapshotContext {
                    workspaces: &workspaces,
                    execution_id: Some("exec-r"),
                    pass_active: false,
                    problem: None,
                    stopping: false,
                    conductor_unavailable: Some("no conductor in this test"),
                    default_harness_unavailable: None,
                },
            )
            .expect("snapshot");

            let expected = reported || failed_in.is_some();
            assert_eq!(snapshot.agent_session_resumable, expected, "{name}");
            // The flag reaches the wire, and a request without it reads as
            // "no session".
            let mut request =
                serde_json::to_value(snapshot.to_request().expect("request")).expect("json");
            assert_eq!(request["agent_session_resumable"], expected, "{name}");
            request
                .as_object_mut()
                .expect("an object")
                .remove("agent_session_resumable");
            let older: narsor_protocol::controller::RunnerSnapshotRequest =
                serde_json::from_value(request).expect("a request of an older runner");
            assert!(!older.agent_session_resumable, "{name}");
        }
    }

    #[test]
    fn the_snapshot_reports_the_usage_limit_wait_of_a_parked_execution() {
        use chrono::TimeZone;
        use narsor_protocol::controller::{RunnerSnapshotRequest, UsageLimitWait};

        let resets_at = Utc.with_ymd_and_hms(2026, 11, 28, 17, 0, 0).unwrap();
        let record = crate::engine::UsageWait {
            state_id: "plan".to_string(),
            action_execution_id: "act-1".to_string(),
            attempt: 1,
            harness: "claude-code".to_string(),
            harness_session_id: "s-1".to_string(),
            resets_at: Some(resets_at),
        };
        let parked = Some(UsageLimitWait {
            harness: "claude-code".to_string(),
            resets_at: Some(resets_at),
        });
        let cases = [
            ("parked", ExecutionStatus::Paused, true, parked),
            (
                "the continuation has started",
                ExecutionStatus::Running,
                false,
                None,
            ),
            (
                "cancelled while parked",
                ExecutionStatus::Cancelled,
                true,
                None,
            ),
        ];
        for (name, status, recorded, expected) in cases {
            let root = TempRoot(
                std::env::temp_dir().join(format!("narsor-usage-wait-{}", uuid::Uuid::new_v4())),
            );
            let store = ExecutionStore::new(&root.0);
            let mut execution = execution("exec-u");
            execution.status = status;
            if recorded {
                execution.metadata = serde_json::json!({ "engine": {
                    "usage_wait": serde_json::to_value(&record).expect("record"),
                } });
            }
            store.save_execution(&execution).expect("execution");
            store
                .event_log("exec-u")
                .append_next(&execution.id, started("act-1"))
                .expect("event");

            let engine = Engine::new(store.clone());
            let workspaces = WorkspaceTracker::new(
                &crate::runner::storage::TaskStorage::new(&root.0),
                &crate::domain::TaskWorkspace::none(),
                std::sync::Arc::new(tokio::sync::Notify::new()),
            );
            let snapshot = build(
                &engine,
                &mut ConversationCache::default(),
                SnapshotContext {
                    workspaces: &workspaces,
                    execution_id: Some("exec-u"),
                    pass_active: false,
                    problem: None,
                    stopping: false,
                    conductor_unavailable: Some("no conductor in this test"),
                    default_harness_unavailable: None,
                },
            )
            .expect("snapshot");

            let mut body =
                serde_json::to_value(snapshot.to_request().expect("request")).expect("json");
            let request: RunnerSnapshotRequest =
                serde_json::from_value(body.clone()).expect("a request");
            assert_eq!(request.usage_wait, expected, "{name}");
            body.as_object_mut()
                .expect("an object")
                .remove("usage_wait");
            let older: RunnerSnapshotRequest =
                serde_json::from_value(body).expect("a request of an older runner");
            assert_eq!(older.usage_wait, None, "{name}");
        }
    }

    /// The daemon reads a stopped local task's summaries with the very
    /// function the runner's snapshot uses: both say the same of the same
    /// storage.
    #[test]
    fn the_snapshot_summarises_attempts_like_a_read_of_the_storage() {
        let root = TempRoot(
            std::env::temp_dir().join(format!("narsor-snapshot-{}", uuid::Uuid::new_v4())),
        );
        let store = ExecutionStore::new(&root.0);
        let execution = execution("exec-1");
        store.save_execution(&execution).expect("execution");
        let log = store.event_log("exec-1");
        log.append_next(&execution.id, started("act-2"))
            .expect("event");
        log.append_next(
            &execution.id,
            EventData::ActionCompleted {
                action_execution_id: "act-2".to_string(),
                output_label: "done".to_string(),
                reason: None,
                additional_data: Default::default(),
                warnings: Vec::new(),
            },
        )
        .expect("event");
        log.append_next(&execution.id, started("act-1"))
            .expect("event");
        let conversations = store.conversation_store("exec-1");
        for (attempt, lines) in [("act-2", 2), ("act-1", 3)] {
            let mut writer = conversations.writer(attempt).expect("writer");
            for line in 0..lines {
                writer
                    .append_narsor(&format!("line {line}"), &[])
                    .expect("line");
            }
            writer.finish().expect("finish");
        }
        conversations.close_attempt("act-2").expect("close");

        let engine = Engine::new(store.clone());
        let workspaces = WorkspaceTracker::new(
            &crate::runner::storage::TaskStorage::new(&root.0),
            &crate::domain::TaskWorkspace::none(),
            std::sync::Arc::new(tokio::sync::Notify::new()),
        );
        let snapshot = build(
            &engine,
            &mut ConversationCache::default(),
            SnapshotContext {
                workspaces: &workspaces,
                execution_id: Some("exec-1"),
                pass_active: false,
                problem: None,
                stopping: false,
                conductor_unavailable: Some("no conductor in this test"),
                default_harness_unavailable: None,
            },
        )
        .expect("snapshot");
        let ConversationAvailability::Live { attempts } = snapshot.conversation else {
            panic!("a live conversation: {:?}", snapshot.conversation);
        };
        let stored =
            read_summaries(&store, "exec-1", &mut ConversationCache::default()).expect("stored");
        assert_eq!(attempts.len(), 2);
        assert_eq!(attempts, stored.attempts);
    }

    /// The size of the snapshot of a long task, so that the limit of the
    /// snapshot route can be judged: 5 000 events, one state visit (one
    /// position, one attempt summary, one harness session with its use) for
    /// about every seven events. The test records what it measures.
    #[test]
    fn the_snapshot_of_a_task_with_five_thousand_events_is_far_below_the_limit() {
        use crate::engine::timeline_file::{record_reading, ReadingBasis, UsageReading};
        use narsor_protocol::api::TokenCounts;

        const EVENTS: usize = 5_000;
        let root = TempRoot(
            std::env::temp_dir().join(format!("narsor-snapshot-size-{}", uuid::Uuid::new_v4())),
        );
        let store = ExecutionStore::new(&root.0);
        let execution = execution("exec-1");
        store.save_execution(&execution).expect("execution");
        let log = store.event_log("exec-1");
        let conversations = store.conversation_store("exec-1");
        let states = ["plan", "implement", "review", "verify"];
        let mut events = 0;
        let mut visit = 0;
        while events + 7 <= EVENTS {
            let state = states[visit % states.len()];
            let attempt = format!("act-{visit:04}");
            let session = format!("session-{visit:04}");
            let append = |data| {
                log.append_next(&execution.id, data).expect("event");
            };
            append(EventData::StateEntered {
                state_id: state.to_string(),
            });
            append(EventData::ActionStarted {
                action_execution_id: attempt.clone(),
                state_id: state.to_string(),
                action_type: "agent".to_string(),
                decision_by: None,
            });
            append(EventData::AgentSessionStarted {
                session_id: session.clone(),
                harness: "claude-code".to_string(),
                action_execution_id: Some(attempt.clone()),
                resumed_session: None,
                model: Some("claude-opus-4".to_string()),
                effort: None,
            });
            append(EventData::AgentMessage {
                session_id: session.clone(),
                content: "Working on it.".to_string(),
                role: "assistant".to_string(),
                action_execution_id: Some(attempt.clone()),
            });
            append(EventData::AgentSessionCompleted {
                session_id: session,
                action_execution_id: Some(attempt.clone()),
                harness_session_id: Some(uuid::Uuid::new_v4().to_string()),
            });
            append(EventData::ActionCompleted {
                action_execution_id: attempt.clone(),
                output_label: "done".to_string(),
                reason: None,
                additional_data: Default::default(),
                warnings: Vec::new(),
            });
            append(EventData::TransitionTaken {
                from_state: state.to_string(),
                to_state: states[(visit + 1) % states.len()].to_string(),
                output_label: "done".to_string(),
            });
            events += 7;
            record_reading(
                &store,
                "exec-1",
                &attempt,
                UsageReading {
                    basis: ReadingBasis::SessionTotal,
                    harness: Some("claude-code".to_string()),
                    model: Some("claude-opus-4".to_string()),
                    total: Some(TokenCounts {
                        input: 120_345,
                        output: 4_321,
                        cache_read: 987_654,
                        cache_write: 23_456,
                    }),
                    cost_usd: Some(1.2345),
                    ..UsageReading::default()
                },
            )
            .expect("reading");
            let mut writer = conversations.writer(&attempt).expect("writer");
            writer.append_narsor("a line", &[]).expect("line");
            writer.finish().expect("finish");
            conversations.close_attempt(&attempt).expect("close");
            visit += 1;
        }

        let engine = Engine::new(store.clone());
        let workspaces = WorkspaceTracker::new(
            &crate::runner::storage::TaskStorage::new(&root.0),
            &crate::domain::TaskWorkspace::none(),
            std::sync::Arc::new(tokio::sync::Notify::new()),
        );
        let snapshot = build(
            &engine,
            &mut ConversationCache::default(),
            SnapshotContext {
                workspaces: &workspaces,
                execution_id: Some("exec-1"),
                pass_active: false,
                problem: None,
                stopping: false,
                conductor_unavailable: Some("no conductor in this test"),
                default_harness_unavailable: None,
            },
        )
        .expect("snapshot");
        let body = serde_json::to_vec(&snapshot.to_request().expect("request")).expect("json");

        println!(
            "snapshot of {events} events ({visit} visits): {} bytes, {:.1} bytes per event, \
             {:.2}% of the {} byte limit",
            body.len(),
            body.len() as f64 / events as f64,
            100.0 * body.len() as f64 / narsor_protocol::controller::MAX_SNAPSHOT_BODY as f64,
            narsor_protocol::controller::MAX_SNAPSHOT_BODY
        );
        assert!(body.len() < narsor_protocol::controller::MAX_SNAPSHOT_BODY);
    }
}
